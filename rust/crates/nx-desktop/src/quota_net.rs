//! Quota HTTP queries, credential renewal, reset-credit entitlement/consume, persistent
//! query policy, in-flight coalescing and the native WinHTTP port.

use crate::assets::PRODUCT_VERSION;
use crate::login::{CancelFlag, CandidateVerifier};
use crate::ports::{Clock, HttpPort, HttpRequest, HttpResponse, PortError};
use crate::vault_store::{
    credential_document, credential_fingerprint, credential_identity_key, strict_login_identity,
    Store,
};
use nx_vault::atomic;
use nx_vault::json::Json;
use nx_vault::settings;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::time::Duration;

pub const BASE_URL: &str = "https://chatgpt.com/backend-api";
pub const PRIMARY_ENDPOINT: &str = "/wham/usage";
pub const PROFILE_ENDPOINT: &str = "/wham/profiles/me";
pub const RESET_DETAIL_ENDPOINT: &str = "/wham/rate-limit-reset-credits";
pub const RESET_CONSUME_ENDPOINT: &str = "/wham/rate-limit-reset-credits/consume";
#[cfg(windows)]
pub(crate) const EARLY_ANCHOR_URL: &str = "https://chatgpt.com/backend-api/codex/responses";
const OAUTH_ISSUER: &str = "https://auth.openai.com";
const OAUTH_REFRESH_URL: &str = "https://auth.openai.com/oauth/token";
const OAUTH_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const RENEWAL_PHASE: &str = "oauth_refresh";
pub const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
pub const DEFAULT_QUERY_TIMEOUT_SECONDS: u64 = 45;
pub(crate) const QUOTA_BUDGET_MS: u64 = 15_000;
pub const MAX_POLICY_BYTES: usize = 1024 * 1024;
const NETWORK_RETRY_SECONDS: f64 = 60.0;
const QUOTA_FORBIDDEN_RETRY_SECONDS: f64 = 900.0;
const LOCAL_CODES: [&str; 12] = [
    "reauth_required",
    "network",
    "timeout",
    "schema",
    "cancelled",
    "response_too_large",
    "missing_snapshot",
    "identity_mismatch",
    "credential_unreadable",
    "query_policy_unavailable",
    "unexpected",
    "reset_uncertain",
];
const SERVER_CODES: [&str; 15] = [
    "account_deactivated",
    "account_suspended",
    "permission_denied",
    "access_denied",
    "forbidden",
    "rate_limit_exceeded",
    "too_many_requests",
    "insufficient_quota",
    "invalid_api_key",
    "invalid_token",
    "token_expired",
    "unauthorized",
    "server_error",
    "internal_error",
    "temporarily_unavailable",
];
const RESET_OUTCOMES: [&str; 4] = ["reset", "already_redeemed", "nothing_to_reset", "no_credit"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryMode {
    Quota,
    Preflight,
    Usage,
    Subscription,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct FlightKey {
    credential: String,
    path: PathBuf,
}

pub(crate) use nx_providers::refresh_schedule::Role as Tier;

#[derive(Clone, Copy)]
pub(crate) struct RefreshContext {
    pub tier: Tier,
    pub trigger: &'static str,
    pub recovering: bool,
}

#[derive(Default)]
struct FlightState {
    finished: bool,
    result: Option<Result<Json, Failure>>,
}

struct Flight {
    state: Mutex<FlightState>,
    condvar: Condvar,
}

#[derive(Default)]
struct FlightTable {
    requests: HashMap<FlightKey, Arc<Flight>>,
    occupied: [bool; 3],
    low_sends: VecDeque<u64>,
    accounts: HashMap<String, usize>,
}

#[derive(Default)]
struct SharedQueries {
    flights: Mutex<FlightTable>,
    available: Condvar,
    spent_grants: Mutex<HashSet<String>>,
}

fn shared_queries(store: &Store) -> Arc<SharedQueries> {
    static STORES: OnceLock<Mutex<HashMap<PathBuf, Weak<SharedQueries>>>> = OnceLock::new();
    let mut stores = STORES
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let path = store.data_dir().to_path_buf();
    if let Some(shared) = stores.get(&path).and_then(Weak::upgrade) {
        return shared;
    }
    stores.retain(|_, entry| entry.strong_count() > 0);
    let shared = Arc::new(SharedQueries::default());
    stores.insert(path, Arc::downgrade(&shared));
    shared
}

impl Flight {
    fn new() -> Self {
        Self {
            state: Mutex::new(FlightState::default()),
            condvar: Condvar::new(),
        }
    }
}

/// Shared, thread-safe quota query state. A fresh `QuotaNet` borrows the
/// injected HTTP/clock ports and this state, so in-flight coalescing and
/// policy cooldowns are shared across callers.
#[doc(hidden)]
pub type ResetSyncHook = Arc<dyn Fn(&str) + Send + Sync>;

pub struct QuotaState {
    store: Store,
    shared: Arc<SharedQueries>,
    probes: Mutex<HashSet<String>>,
    reset_sync_hook: Mutex<Option<ResetSyncHook>>,
}

impl QuotaState {
    pub fn new(store: Store) -> Self {
        Self {
            shared: shared_queries(&store),
            store,
            probes: Mutex::new(HashSet::new()),
            reset_sync_hook: Mutex::new(None),
        }
    }

    pub(crate) fn low_ready_at(&self, now: u64) -> u64 {
        let table = self
            .shared
            .flights
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if table.low_sends.len() < 5 {
            return now;
        }
        table
            .low_sends
            .front()
            .map_or(now, |stamp| now.max(stamp.saturating_add(600_000)))
    }

    fn reserve_low_send(&self, now: u64) -> bool {
        let mut table = self
            .shared
            .flights
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        table
            .low_sends
            .retain(|stamp| now.saturating_sub(*stamp) < 600_000);
        if table.low_sends.len() >= 5 {
            return false;
        }
        table.low_sends.push_back(now);
        true
    }

    pub(crate) fn diagnose(&self, email: &str, context: RefreshContext, mut row: Json) {
        let account = {
            let mut table = self
                .shared
                .flights
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let next = table.accounts.len() + 1;
            *table.accounts.entry(email.to_owned()).or_insert(next)
        };
        row.set("account", account.into());
        row.set(
            "tier",
            match context.tier {
                Tier::Active => "active",
                Tier::NextUp => "next_up",
                Tier::Pool => "pool",
            }
            .into(),
        );
        row.set("trigger", context.trigger.into());
        row.set("recovering", context.recovering.into());
        crate::service::diagnostics::append(&self.store, &row);
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    #[doc(hidden)]
    pub fn set_reset_sync_hook(&self, hook: Option<ResetSyncHook>) {
        *self
            .reset_sync_hook
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = hook;
    }

    fn notify_reset_sync(&self, event: &str) {
        let hook = self
            .reset_sync_hook
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(hook) = hook {
            hook(event);
        }
    }
}

fn next_round() -> i64 {
    use std::sync::atomic::{AtomicI64, Ordering};
    static FIRST: OnceLock<i64> = OnceLock::new();
    static SEQUENCE: AtomicI64 = AtomicI64::new(0);
    *FIRST.get_or_init(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_micros() as i64)
    }) + SEQUENCE.fetch_add(1, Ordering::Relaxed)
}

fn retryable_primary(failure: &Failure) -> bool {
    (matches!(failure.code.as_str(), Some("network" | "timeout"))
        && !matches!(
            failure.details.str_at("transport_error"),
            Some("tls_certificate" | "http_protocol")
        ))
        || (failure
            .code
            .as_i64()
            .is_some_and(|code| (502..=504).contains(&code))
            && failure.details.bool_at("has_retry_after") != Some(true))
}

#[derive(Clone)]
struct Failure {
    code: Json,
    details: Json,
    paused: bool,
    retry_at: Option<f64>,
    recorded: bool,
    delivery_fingerprint: Option<String>,
    delivery_policy_fingerprint: Option<String>,
}

impl Failure {
    fn new(code: Json) -> Self {
        Self {
            code,
            details: Json::Object(Vec::new()),
            paused: false,
            retry_at: None,
            recorded: false,
            delivery_fingerprint: None,
            delivery_policy_fingerprint: None,
        }
    }

    fn code_str(code: &str) -> Self {
        Self::new(Json::from(code))
    }

    fn with_phase(mut self, phase: &str) -> Self {
        self.details.set("phase", Json::from(phase));
        self
    }

    fn with_details(mut self, details: Json) -> Self {
        self.details = details;
        self
    }

    fn with_policy(mut self, status: &PolicyStatus, recorded: bool) -> Self {
        self.paused = status.paused;
        self.retry_at = status.retry_at;
        self.recorded = recorded;
        if status.error_code.as_ref() == Some(&Json::from("query_policy_unavailable")) {
            self.code = Json::from("query_policy_unavailable");
            self.paused = true;
            self.retry_at = None;
        }
        self
    }

    fn policy_unavailable(recorded: bool) -> Self {
        Self {
            code: Json::from("query_policy_unavailable"),
            details: Json::object([("phase", Json::from("policy"))]),
            paused: true,
            retry_at: None,
            recorded,
            delivery_fingerprint: None,
            delivery_policy_fingerprint: None,
        }
    }

    fn is_cancelled(&self) -> bool {
        self.code.as_str() == Some("cancelled")
    }

    fn with_delivery_fingerprints(mut self, credential: &str, policy: &str) -> Self {
        self.delivery_fingerprint = Some(credential.to_owned());
        self.delivery_policy_fingerprint = Some(policy.to_owned());
        self
    }

    fn to_json(&self, email: &str, now: i64, identity_verified: bool) -> Json {
        let mut object = Json::object([
            ("email", Json::from(email)),
            ("ok", Json::Bool(false)),
            ("err", Json::from(message_for(&self.code))),
            ("error_code", self.code.clone()),
            ("unsupported", Json::Bool(false)),
            ("attempted_at", Json::Int(now)),
            ("paused", Json::Bool(self.paused)),
            ("retry_at", optional_number(self.retry_at)),
            ("identity_verified", Json::Bool(identity_verified)),
        ]);
        for key in [
            "http_status",
            "request_id",
            "server_error_code",
            "phase",
            "transport_error",
            "timeout_ms",
            "elapsed_ms",
            "request_sent",
            "quota_sent_at",
            "quota_round",
            "policy_shortcut",
        ] {
            if let Some(value) = self.details.get(key) {
                if !value.is_null() {
                    object.set(key, value.clone());
                }
            }
        }
        if object.get("phase").is_none() {
            object.set("phase", Json::from("quota"));
        }
        object
    }
}

pub struct QuotaNet<'a, H: HttpPort + ?Sized, C: Clock + ?Sized> {
    http: &'a H,
    clock: &'a C,
    state: &'a QuotaState,
    context: Option<RefreshContext>,
    foreground_slot: Option<usize>,
}

impl<'a, H: HttpPort + ?Sized, C: Clock + ?Sized> QuotaNet<'a, H, C> {
    pub fn new(http: &'a H, clock: &'a C, state: &'a QuotaState) -> Self {
        Self {
            http,
            clock,
            state,
            context: None,
            foreground_slot: None,
        }
    }

    pub(crate) fn scheduled(mut self, context: RefreshContext) -> Self {
        self.context = Some(context);
        self
    }

    pub(crate) fn foreground(mut self, slot: usize) -> Self {
        self.foreground_slot = Some(slot);
        self
    }

    pub fn refresh(&self, email: &str, current: bool, cancel: Option<&CancelFlag>) -> Json {
        self.query(email, current, QueryMode::Quota, cancel)
    }

    pub fn query_usage(&self, email: &str, current: bool, cancel: Option<&CancelFlag>) -> Json {
        self.query(email, current, QueryMode::Usage, cancel)
    }

    #[cfg(windows)]
    pub(crate) fn reset_details(&self, email: &str, current: bool, cancel: &CancelFlag) -> Json {
        let now = self.clock.now_unix();
        let store = &self.state.store;
        let result = (|| {
            let path = if current {
                store.auth_path().to_path_buf()
            } else {
                store
                    .snapshot_path(email)
                    .map_err(|_| Failure::code_str("credential_unreadable"))?
            };
            let (raw, before) = store
                .read_credential_file_with_fingerprint(&path)
                .map_err(|_| Failure::code_str("credential_unreadable"))?;
            let document = credential_document(&raw)
                .map_err(|_| Failure::code_str("credential_unreadable"))?;
            if !document.email.eq_ignore_ascii_case(email)
                || document.workspace != document.account_id
                || document.account_id.is_empty()
            {
                return Err(Failure::code_str("identity_mismatch"));
            }
            let credential = credential_fingerprint(&raw)
                .map_err(|_| Failure::code_str("credential_unreadable"))?;
            for scope in ["quota_high", "reset_credits"] {
                let status =
                    policy_status(self.state, now as f64, email, &credential, false, scope)
                        .map_err(|_| Failure::policy_unavailable(true))?;
                if !status.ready {
                    return Err(Failure::code_str("deferred"));
                }
            }
            check_delivery(store, &path, &before, Some(cancel))?;
            let deadline = self.clock.monotonic_ms() + QUOTA_BUDGET_MS;
            let request = HttpRequest {
                method: "GET".into(),
                url: format!("{BASE_URL}{RESET_DETAIL_ENDPOINT}"),
                headers: quota_headers(&document.access_token, &document.account_id),
                body: Vec::new(),
            };
            let detail = self
                .send_with_cancel(
                    &request,
                    "reset_credits",
                    deadline,
                    Some(cancel),
                    Some(&mut || {}),
                )
                .and_then(|response| {
                    decode_json_response(response, "reset_credits", self.clock.now_unix())
                });
            check_delivery(store, &path, &before, Some(cancel))?;
            let detail = detail.map_err(|failure| {
                let scope = if failure.code.as_str() == Some("reauth_required") {
                    "account"
                } else {
                    "reset_credits"
                };
                self.record_failure(
                    email,
                    &credential,
                    &failure,
                    scope,
                    self.clock.now_unix() as f64,
                )
            })?;
            Ok(Json::object([
                ("ok", true.into()),
                (
                    "banked_resets",
                    normalize_banked_resets(Some(&reset_payload(&detail))),
                ),
                ("reset_details_fetched_at", self.clock.now_unix().into()),
            ]))
        })();
        result.unwrap_or_else(|failure: Failure| failure.to_json(email, now, false))
    }

    #[cfg(windows)]
    pub(crate) fn candidate_policy_allows(&self, email: &str, path: &Path) -> bool {
        let Ok((bytes, _)) = self.state.store.read_credential_file_with_fingerprint(path) else {
            return false;
        };
        let Ok(credential) = credential_fingerprint(&bytes) else {
            return false;
        };
        policy_status(
            self.state,
            self.clock.now_unix() as f64,
            email,
            &credential,
            false,
            if self.context.is_some() {
                "quota_high"
            } else {
                "account"
            },
        )
        .is_ok_and(|status| status.ready || legacy_reauth(&status, &bytes))
    }

    pub fn query(
        &self,
        email: &str,
        current: bool,
        mode: QueryMode,
        cancel: Option<&CancelFlag>,
    ) -> Json {
        self.query_with_delivery(email, current, mode, cancel, &mut None)
    }

    #[cfg(windows)]
    pub(crate) fn early_anchor_quota(
        &self,
        email: &str,
        path: &Path,
        before: &str,
        raw: &[u8],
        cancel: &CancelFlag,
    ) -> Option<Json> {
        let document = credential_document(raw).ok()?;
        let fingerprint = credential_fingerprint(raw).ok()?;
        if document.email != email
            || document.workspace != document.account_id
            || !policy_status(
                self.state,
                self.clock.now_unix() as f64,
                email,
                &fingerprint,
                true,
                "account",
            )
            .ok()?
            .ready
        {
            return None;
        }
        let result = self.primary_work(
            email,
            path,
            before,
            &document.access_token,
            &document.account_id,
            Some(cancel),
            self.clock.monotonic_ms().saturating_add(15_000),
            next_round(),
        );
        match result {
            Ok(value) => {
                policy_succeeded(self.state, email, &fingerprint).ok()?;
                Some(value)
            }
            Err(failure) => {
                self.record_failure(
                    email,
                    &fingerprint,
                    &failure,
                    "account",
                    self.clock.now_unix() as f64,
                );
                None
            }
        }
    }

    pub(crate) fn query_with_delivery(
        &self,
        email: &str,
        current: bool,
        mode: QueryMode,
        cancel: Option<&CancelFlag>,
        delivered_credential: &mut Option<String>,
    ) -> Json {
        let now_i = self.clock.now_unix();
        let now = now_i as f64;
        let store = &self.state.store;
        let path = if current {
            store.auth_path().to_path_buf()
        } else {
            match store.snapshot_path(email) {
                Ok(path) => path,
                Err(_) => {
                    return Failure::code_str("credential_unreadable")
                        .with_phase("credentials")
                        .to_json(email, now_i, false)
                }
            }
        };
        if !path.is_file() {
            return Failure::code_str("missing_snapshot")
                .with_phase("credentials")
                .to_json(email, now_i, false);
        }
        let (raw_bytes, before) = match store.read_credential_file_with_fingerprint(&path) {
            Ok(value) => value,
            Err(_) => {
                return Failure::code_str("credential_unreadable")
                    .with_phase("credentials")
                    .to_json(email, now_i, false)
            }
        };
        *delivered_credential = Some(before.clone());
        let credential_fp = match credential_fingerprint(&raw_bytes) {
            Ok(value) => value,
            Err(_) => {
                return Failure::code_str("credential_unreadable")
                    .with_phase("credentials")
                    .to_json(email, now_i, false)
            }
        };
        let document = match credential_document(&raw_bytes) {
            Ok(document) => document,
            Err(_) => {
                return Failure::code_str("credential_unreadable")
                    .with_phase("credentials")
                    .to_json(email, now_i, false)
            }
        };
        if !document.email.eq_ignore_ascii_case(email)
            || document.workspace != document.account_id
            || document.account_id.trim().is_empty()
        {
            return Failure::code_str("identity_mismatch")
                .with_phase("credentials")
                .to_json(email, now_i, false);
        }
        let tier = self
            .context
            .map_or(if current { Tier::Active } else { Tier::NextUp }, |ctx| {
                ctx.tier
            });
        let scope = match self.context.map(|ctx| ctx.tier) {
            _ if self.foreground_slot.is_some()
                || self.context.is_some_and(|ctx| ctx.trigger == "manual_one") =>
            {
                "quota_manual"
            }
            Some(Tier::Pool) => "quota_low",
            Some(_) => "quota_high",
            None => "account",
        };
        let timeout_ms = (query_timeout(store) * 1000.0) as u64;
        let timeout_ms = self
            .context
            .map_or(timeout_ms, |_| timeout_ms.min(QUOTA_BUDGET_MS));
        let deadline_ms = self.clock.monotonic_ms().saturating_add(timeout_ms);
        let mut identity_verified = false;
        let mut quota_round = None;
        let mut quota_sent_at = None;
        let mut delivered_policy_fp = credential_fp.clone();
        let outcome: Result<Json, Failure> = (|| {
            let flight_key = FlightKey {
                credential: credential_fp.clone(),
                path: path.clone(),
            };
            let slot = self.foreground_slot.unwrap_or_else(|| tier.index());
            let (raw, _shared) = self.run_flight(&flight_key, slot, deadline_ms, cancel, || {
                let round = next_round();
                let protection_scope = if self
                    .context
                    .is_some_and(|context| context.recovering && context.tier == Tier::Active)
                    && scope != "quota_manual"
                {
                    "quota_probe"
                } else {
                    scope
                };
                let status = policy_status(
                    self.state,
                    self.clock.now_unix() as f64,
                    email,
                    &credential_fp,
                    true,
                    protection_scope,
                )
                .map_err(|_| Failure::policy_unavailable(true))?;
                let has_refresh = refresh_token(&document.document).is_some();
                let legacy_reauth = legacy_reauth(&status, &raw_bytes);
                if !status.ready && !legacy_reauth {
                    let mut details = status.details_json();
                    details.set("policy_shortcut", true.into());
                    details.set("request_sent", false.into());
                    details.set("quota_round", round.into());
                    return Err(Failure {
                        code: status.error_code.unwrap_or_else(|| "unexpected".into()),
                        details,
                        paused: status.paused,
                        retry_at: status.retry_at,
                        recorded: true,
                        delivery_fingerprint: None,
                        delivery_policy_fingerprint: None,
                    });
                }
                let query = |fingerprint: &str, token: &str| {
                    self.primary_work(
                        email,
                        &path,
                        fingerprint,
                        token,
                        &document.account_id,
                        cancel,
                        deadline_ms,
                        round,
                    )
                };
                let result = (|| {
                    if !legacy_reauth {
                        match query(&before, &document.access_token) {
                            Err(failure)
                                if has_refresh
                                    && failure.code.as_str() == Some("reauth_required") => {}
                            Err(failure)
                                if failure.code.as_str() == Some("identity_mismatch")
                                    && refresh_token(&document.document).is_some_and(|token| {
                                        store.raw_fingerprint(&path).as_deref()
                                            != Some(before.as_str())
                                            && self
                                                .state
                                                .shared
                                                .spent_grants
                                                .lock()
                                                .unwrap_or_else(|error| error.into_inner())
                                                .contains(&nx_vault::sha256::digest_hex(
                                                    token.as_bytes(),
                                                ))
                                    }) => {}
                            other => return other.map(|value| (value, before.clone())),
                        }
                    }
                    self.renew_credential(&path, &before, &raw_bytes, cancel, deadline_ms, round)
                })();
                match result {
                    Ok((mut value, delivery_fp)) => {
                        value.set("quota_round", round.into());
                        value.set("delivery_fingerprint", delivery_fp.into());
                        Ok(value)
                    }
                    Err(mut failure) => {
                        failure.details.set("quota_round", round.into());
                        let policy_fingerprint = failure
                            .delivery_policy_fingerprint
                            .as_deref()
                            .unwrap_or(&credential_fp);
                        let scope = if failure.code == Json::Int(429)
                            || failure.code.as_str() == Some("reauth_required")
                            || failure.details.str_at("phase") == Some(RENEWAL_PHASE)
                                && legacy_reauth
                        {
                            "account"
                        } else {
                            scope
                        };
                        Err(self.record_failure(
                            email,
                            policy_fingerprint,
                            &failure,
                            scope,
                            self.clock.now_unix() as f64,
                        ))
                    }
                }
            })?;
            let delivery_fp = raw.str_at("delivery_fingerprint").unwrap_or(&before);
            let renewed;
            let renewal = delivery_fp != before;
            let (before, document, credential_fp) = if renewal {
                let (bytes, fingerprint) = store
                    .read_credential_file_with_fingerprint(&path)
                    .map_err(|_| {
                        Failure::code_str("credential_unreadable").with_phase(RENEWAL_PHASE)
                    })?;
                if fingerprint != delivery_fp {
                    return Err(Failure::code_str("identity_mismatch").with_phase(RENEWAL_PHASE));
                }
                *delivered_credential = Some(delivery_fp.to_owned());
                renewed = credential_document(&bytes).map_err(|_| {
                    Failure::code_str("credential_unreadable").with_phase(RENEWAL_PHASE)
                })?;
                let fingerprint = credential_fingerprint(&bytes).map_err(|_| {
                    Failure::code_str("credential_unreadable").with_phase(RENEWAL_PHASE)
                })?;
                delivered_policy_fp.clone_from(&fingerprint);
                policy_succeeded(self.state, email, &fingerprint)
                    .map_err(|_| Failure::policy_unavailable(false))?;
                (delivery_fp.to_owned(), &renewed, fingerprint)
            } else {
                (before.clone(), &document, credential_fp.clone())
            };
            quota_round = raw.int_at("quota_round");
            quota_sent_at = raw.int_at("quota_sent_at");
            let quota_read_at = self.clock.now_unix();
            identity_verified = true;
            match mode {
                QueryMode::Usage => {
                    check_delivery(&self.state.store, &path, &before, cancel)?;
                    check_deadline(self.clock, deadline_ms)?;
                    let usage_raw = self
                        .http_get_json(
                            PROFILE_ENDPOINT,
                            &document.access_token,
                            &document.account_id,
                            deadline_ms,
                        )
                        .map_err(|failure| {
                            if renewal && failure.code.as_str() == Some("reauth_required") {
                                failure.with_phase(RENEWAL_PHASE)
                            } else {
                                failure.with_phase("usage")
                            }
                        })?;
                    let payload =
                        usage_payload(&usage_raw).map_err(|failure| failure.with_phase("usage"))?;
                    let mut result = normalize_usage(&payload, now_i)?;
                    check_delivery(&self.state.store, &path, &before, cancel)?;
                    if policy_succeeded(self.state, email, &credential_fp).is_err() {
                        return Err(Failure::policy_unavailable(false));
                    }
                    result.set("paused", Json::Bool(false));
                    result.set("retry_at", Json::Null);
                    result.set("identity_verified", Json::Bool(true));
                    Ok(result)
                }
                QueryMode::Subscription => {
                    let payload =
                        limits_payload(&raw).map_err(|failure| failure.with_phase("quota"))?;
                    let mut value = normalize_limits(&payload, email, quota_read_at)
                        .map_err(|failure| failure.with_phase("quota"))?;
                    let plan = value.str_at("plan").unwrap_or("unknown").to_owned();
                    let mut result = subscription_from_credential(&document.document, email);
                    result.set("ok", Json::Bool(true));
                    result.set("plan", Json::from(plan));
                    result.set("checked_at", Json::Int(now_i));
                    result.set("account_read_ok", Json::Bool(true));
                    check_delivery(&self.state.store, &path, &before, cancel)?;
                    if policy_succeeded(self.state, email, &credential_fp).is_err() {
                        return Err(Failure::policy_unavailable(false));
                    }
                    result.set("identity_verified", Json::Bool(true));
                    value.set("identity_verified", Json::Bool(true));
                    result.set("rateLimits", value);
                    Ok(result)
                }
                QueryMode::Preflight | QueryMode::Quota => {
                    let mut payload =
                        limits_payload(&raw).map_err(|failure| failure.with_phase("quota"))?;
                    let preflight = mode == QueryMode::Preflight;
                    let mut warning: Option<Json> = None;
                    let mut details_at: Option<i64> = None;
                    if !preflight {
                        let optional = policy_status(
                            self.state,
                            now,
                            email,
                            &credential_fp,
                            false,
                            "reset_credits",
                        )
                        .map_err(|_| Failure::policy_unavailable(false))?;
                        if !optional.ready {
                            let code = optional
                                .error_code
                                .clone()
                                .unwrap_or_else(|| Json::from("unexpected"));
                            let mut warning_json = Failure {
                                code,
                                details: optional.details_json(),
                                paused: optional.paused,
                                retry_at: optional.retry_at,
                                recorded: true,
                                delivery_fingerprint: None,
                                delivery_policy_fingerprint: None,
                            }
                            .to_json(email, now_i, identity_verified);
                            warning_json.remove("email");
                            warning_json.set("scope", Json::from("reset_credits"));
                            warning = Some(warning_json);
                        } else {
                            check_delivery(&self.state.store, &path, &before, cancel)
                                .map_err(|failure| failure.with_phase("reset_credits"))?;
                            check_deadline(self.clock, deadline_ms)
                                .map_err(|failure| failure.with_phase("reset_credits"))?;
                            match self.http_get_json(
                                RESET_DETAIL_ENDPOINT,
                                &document.access_token,
                                &document.account_id,
                                deadline_ms,
                            ) {
                                Ok(detail) => {
                                    let reset = reset_payload(&detail);
                                    payload.set("rateLimitResetCredits", reset);
                                    details_at = Some(self.clock.now_unix());
                                }
                                Err(failure) => {
                                    let failure = failure.with_phase("reset_credits");
                                    if fatal_reset_code(&failure.code) {
                                        return Err(failure);
                                    }
                                    let recorded = self.record_failure(
                                        email,
                                        &credential_fp,
                                        &failure,
                                        "reset_credits",
                                        now,
                                    );
                                    if recorded.code.as_str() == Some("query_policy_unavailable") {
                                        return Err(recorded);
                                    }
                                    let mut warning_json =
                                        recorded.to_json(email, now_i, identity_verified);
                                    warning_json.remove("email");
                                    warning_json.set("scope", Json::from("reset_credits"));
                                    if recorded.code == Json::Int(403) {
                                        warning_json.set(
                                            "err",
                                            Json::from(
                                                "额度重置详情不可用，已暂停该接口；主额度查询继续",
                                            ),
                                        );
                                    }
                                    warning = Some(warning_json);
                                }
                            }
                        }
                    }
                    let mut result = normalize_limits(&payload, email, quota_read_at)
                        .map_err(|failure| failure.with_phase("quota"))?;
                    if let Some(details_at) = details_at {
                        result.set("reset_details_fetched_at", Json::Int(details_at));
                    } else {
                        result.set("reset_details_skipped", Json::Bool(true));
                    }
                    if let Some(warning) = warning {
                        let paused = warning.bool_at("paused").unwrap_or(false);
                        let retry_at = warning.get("retry_at").cloned().unwrap_or(Json::Null);
                        result.set("query_warning", warning);
                        result.set("paused", Json::Bool(paused));
                        result.set("retry_at", retry_at);
                    } else {
                        result.set("paused", Json::Bool(false));
                        result.set("retry_at", Json::Null);
                    }
                    check_delivery(&self.state.store, &path, &before, cancel)?;
                    let warning_scope = result
                        .get_path(&["query_warning", "scope"])
                        .and_then(Json::as_str);
                    if warning_scope.is_none_or(|scope| scope == "reset_credits") {
                        if policy_primary_succeeded(self.state, email, &credential_fp, scope)
                            .is_err()
                        {
                            return Err(Failure::policy_unavailable(false));
                        }
                        result.set("paused", Json::Bool(false));
                        result.set("retry_at", Json::Null);
                    }
                    result.set("identity_verified", Json::Bool(true));
                    Ok(result)
                }
            }
        })();
        match outcome {
            Ok(mut result) => {
                if let Some(round) = quota_round {
                    result.set("quota_round", round.into());
                    result.set("request_sent", quota_sent_at.is_some().into());
                }
                if let Some(sent_at) = quota_sent_at {
                    result.set("quota_sent_at", sent_at.into());
                }
                result
            }
            Err(mut failure) => {
                if let (Some(credential), Some(policy)) = (
                    failure.delivery_fingerprint.take(),
                    failure.delivery_policy_fingerprint.take(),
                ) {
                    *delivered_credential = Some(credential);
                    delivered_policy_fp = policy;
                }
                let failure = if failure.recorded {
                    failure
                } else {
                    let scope = if failure.code.as_str() == Some("reauth_required") {
                        "account"
                    } else {
                        scope
                    };
                    self.record_failure(email, &delivered_policy_fp, &failure, scope, now)
                };
                let still_verified = identity_verified
                    && !matches!(
                        failure.code.as_str(),
                        Some("reauth_required" | "identity_mismatch" | "cancelled")
                    )
                    && failure.code != Json::Int(401)
                    && failure.code != Json::Int(403)
                    && self.state.store.raw_fingerprint(&path).as_deref()
                        == Some(delivered_credential.as_deref().unwrap_or(&before));
                failure.to_json(email, now_i, still_verified)
            }
        }
    }

    fn record_failure(
        &self,
        email: &str,
        credential: &str,
        failure: &Failure,
        scope: &str,
        now: f64,
    ) -> Failure {
        if matches!(
            failure.code.as_str(),
            Some("cancelled" | "identity_mismatch" | "deferred")
        ) {
            let mut failure = failure.clone();
            failure.recorded = true;
            return failure;
        }
        let mut recorded = match policy_failed(
            self.state,
            now,
            email,
            credential,
            &failure.code,
            &failure.details,
            scope,
        ) {
            Ok(status) => failure.clone().with_policy(&status, true),
            Err(_) => Failure::policy_unavailable(true),
        };
        recorded.delivery_fingerprint = failure.delivery_fingerprint.clone();
        recorded.delivery_policy_fingerprint = failure.delivery_policy_fingerprint.clone();
        recorded
    }

    #[allow(clippy::too_many_arguments)]
    fn renew_credential(
        &self,
        path: &Path,
        before: &str,
        raw: &[u8],
        cancel: Option<&CancelFlag>,
        deadline_ms: u64,
        round: i64,
    ) -> Result<(Json, String), Failure> {
        let failure = |code| Failure::code_str(code).with_phase(RENEWAL_PHASE);
        let store = &self.state.store;
        let document = credential_document(raw).map_err(|_| failure("credential_unreadable"))?;
        let identity = crate::account_switch::credential_identity(raw)
            .map_err(|_| failure("identity_mismatch"))?;
        let mut spent = self
            .state
            .shared
            .spent_grants
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let _lock = nx_vault::exclusive_store_lock(store.snapshots_dir())
            .map_err(|_| failure("deferred"))?;
        if crate::account_switch::journal_requires_recovery(store).unwrap_or(true) {
            return Err(failure("deferred"));
        }
        if cancel.is_some_and(CancelFlag::is_cancelled) {
            return Err(failure("cancelled"));
        }
        // Use the same cross-process lock as the Codex auth store. This covers
        // the last read, server verification and replace of a live grant.
        let _auth_lock = if store.codex_home().is_dir() {
            let path = atomic::assert_safe_path(&store.codex_home().join("auth.lock"))
                .map_err(|_| failure("credential_unreadable"))?;
            let lock = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(path)
                .map_err(|_| failure("deferred"))?;
            lock.try_lock().map_err(|_| failure("deferred"))?;
            Some(lock)
        } else {
            None
        };
        let previous =
            fs::read(atomic::assert_safe_path(path).map_err(|_| failure("credential_unreadable"))?)
                .map_err(|_| failure("credential_unreadable"))?;
        let fingerprint = nx_vault::sha256::digest_hex(&previous);
        if fingerprint != before {
            if crate::account_switch::credential_identity(&previous).as_ref() != Ok(&identity) {
                return Err(failure("identity_mismatch"));
            }
            let decoded = nx_vault::credential::decode_credential_bytes(&previous)
                .map_err(|_| failure("credential_unreadable"))?;
            let current =
                credential_document(&decoded).map_err(|_| failure("credential_unreadable"))?;
            if current.access_token == document.access_token {
                return Err(failure("deferred"));
            }
            let policy_fingerprint =
                credential_fingerprint(&decoded).map_err(|_| failure("credential_unreadable"))?;
            let quota = self
                .primary_work(
                    &document.email,
                    path,
                    &fingerprint,
                    &current.access_token,
                    &document.account_id,
                    cancel,
                    deadline_ms,
                    round,
                )
                .map_err(|failure| {
                    if failure.code.as_str() == Some("reauth_required") {
                        failure.with_phase(RENEWAL_PHASE)
                    } else {
                        failure
                    }
                });
            return match quota {
                Ok(value) => Ok((value, fingerprint)),
                Err(failure) => {
                    if store.raw_fingerprint(path).as_deref() == Some(fingerprint.as_str()) {
                        Err(failure.with_delivery_fingerprints(&fingerprint, &policy_fingerprint))
                    } else {
                        Err(failure)
                    }
                }
            };
        }
        let token = refresh_token(&document.document).ok_or_else(|| failure("reauth_required"))?;
        let grant = nx_vault::sha256::digest_hex(token.as_bytes());
        if spent.contains(&grant) {
            return Err(failure("reauth_required"));
        }
        // Active auth and the DPAPI snapshot may contain the same grant.
        // Mirror just the rotation fields into that copy if it is still ours.
        let snapshot = store
            .snapshot_path(&document.email)
            .map_err(|_| failure("credential_unreadable"))?;
        let sibling = if path == store.auth_path() {
            snapshot.as_path()
        } else {
            store.auth_path()
        };
        let sibling_before = atomic::assert_safe_path(sibling)
            .ok()
            .and_then(|path| fs::read(path).ok())
            .and_then(|bytes| {
                let sibling_identity = crate::account_switch::credential_identity(&bytes).ok()?;
                if sibling_identity != identity {
                    return None;
                }
                let sibling_plain = nx_vault::credential::decode_credential_bytes(&bytes).ok()?;
                let sibling_document = credential_document(&sibling_plain).ok()?;
                (refresh_token(&sibling_document.document) == Some(token))
                    .then_some((bytes, sibling_document.document))
            });
        let mut updated = document.document.clone();
        let tokens = updated.get_mut("tokens").ok_or_else(|| failure("schema"))?;
        let client_id = match tokens.get("oauth_provenance") {
            None | Some(Json::Null) => OAUTH_CLIENT_ID,
            Some(provenance)
                if provenance
                    .str_at("issuer")
                    .is_some_and(|issuer| issuer.trim_end_matches('/') == OAUTH_ISSUER) =>
            {
                provenance
                    .str_at("client_id")
                    .filter(|value| !value.trim().is_empty())
                    .ok_or_else(|| failure("schema"))?
            }
            Some(_) => return Err(failure("schema")),
        };
        let body = Json::object([
            ("client_id", client_id.into()),
            ("grant_type", "refresh_token".into()),
            ("refresh_token", token.into()),
        ])
        .to_bytes()
        .map_err(|_| failure("schema"))?;
        let request = HttpRequest {
            method: "POST".to_owned(),
            url: OAUTH_REFRESH_URL.to_owned(),
            headers: vec![("Content-Type".to_owned(), "application/json".to_owned())],
            body,
        };
        // A failed or interrupted exchange may have consumed the old grant.
        // Other paths may reuse it only after a verified exchange leaves it current.
        spent.insert(grant.clone());
        let response = self
            .send_request(&request, RENEWAL_PHASE, deadline_ms)
            .map_err(renewal_failure)?;
        if response.status == 400 && response.body.len() <= 16 * 1024 {
            let rejected = Json::parse_bytes(&response.body).ok().is_some_and(|body| {
                let code = body
                    .str_at("error")
                    .or_else(|| body.get("error")?.str_at("code"));
                matches!(
                    code,
                    Some(
                        "invalid_grant"
                            | "refresh_token_expired"
                            | "refresh_token_reused"
                            | "refresh_token_invalidated"
                    )
                )
            });
            if rejected {
                return Err(failure("reauth_required"));
            }
        }
        let issued = decode_json_response(response, RENEWAL_PHASE, self.clock.now_unix())
            .map_err(renewal_failure)?;
        let rotated_grant = issued
            .str_at("refresh_token")
            .is_some_and(|next| next != token && !next.trim().is_empty());
        let access = issued
            .str_at("access_token")
            .filter(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_graphic()))
            .ok_or_else(|| failure("reauth_required"))?;
        tokens.set("access_token", access.into());
        for key in ["id_token", "refresh_token"] {
            if let Some(value) = issued.str_at(key).filter(|value| !value.trim().is_empty()) {
                tokens.set(key, value.into());
            }
        }
        let now = self.clock.now_unix();
        let seconds = now.rem_euclid(86_400);
        updated.set(
            "last_refresh",
            format!(
                "{}T{:02}:{:02}:{:02}Z",
                crate::service::utc_day(now),
                seconds / 3600,
                seconds / 60 % 60,
                seconds % 60,
            )
            .into(),
        );
        let plain = updated.to_bytes().map_err(|_| failure("schema"))?;
        if crate::account_switch::credential_identity(&plain).as_ref() != Ok(&identity)
            || credential_document(&plain).is_err()
        {
            return Err(failure("identity_mismatch"));
        }
        // The OAuth response can omit its ID token. Prove the new access
        // token's account/workspace independently before any write.
        let quota = self
            .primary_work(
                &document.email,
                path,
                before,
                access,
                &document.account_id,
                None,
                deadline_ms,
                round,
            )
            .map_err(renewal_failure)?;
        let publish = |path: &Path, previous: &[u8], plain: Vec<u8>| {
            let replacement = if path == store.auth_path() {
                plain
            } else {
                nx_vault::credential::encode_credential_bytes(&plain)
                    .map_err(|_| failure("credential_unreadable"))?
            };
            crate::account_switch::publish_credential_rotation(path, previous, &replacement)
                .map_err(|_| failure("credential_unreadable"))?;
            Ok(nx_vault::sha256::digest_hex(&replacement))
        };
        let fingerprint = publish(path, &previous, plain)?;
        if let Some((previous, mut sibling_document)) = sibling_before {
            let sibling_fp = credential_fingerprint(&previous).ok();
            let mirror = (|| {
                let tokens = sibling_document
                    .get_mut("tokens")
                    .ok_or_else(|| failure("schema"))?;
                tokens.set("access_token", access.into());
                for key in ["id_token", "refresh_token"] {
                    if let Some(value) = issued.str_at(key).filter(|value| !value.trim().is_empty())
                    {
                        tokens.set(key, value.into());
                    }
                }
                if let Some(refresh) = updated.get("last_refresh") {
                    sibling_document.set("last_refresh", refresh.clone());
                }
                let plain = sibling_document.to_bytes().map_err(|_| failure("schema"))?;
                publish(sibling, &previous, plain)
            })();
            if mirror.is_err() {
                if let Some(sibling_fp) = sibling_fp {
                    // Keep the stale copy paused even after a process restart.
                    self.record_failure(
                        &document.email,
                        &sibling_fp,
                        &failure("reauth_required"),
                        "account",
                        self.clock.now_unix() as f64,
                    );
                }
            }
        }
        if !rotated_grant {
            spent.remove(&grant);
        }
        Ok((quota, fingerprint))
    }

    fn primary_work(
        &self,
        email: &str,
        path: &Path,
        before: &str,
        token: &str,
        account_id: &str,
        cancel: Option<&CancelFlag>,
        deadline_ms: u64,
        round: i64,
    ) -> Result<Json, Failure> {
        let request = HttpRequest {
            method: "GET".to_owned(),
            url: format!("{BASE_URL}{PRIMARY_ENDPOINT}"),
            headers: quota_headers(token, account_id),
            body: Vec::new(),
        };
        let mut first_failure = None;
        let mut last_sent_at = None;
        for attempt in 1..=if self.context.is_some() { 2 } else { 1 } {
            check_delivery(&self.state.store, path, before, cancel)?;
            check_deadline(self.clock, deadline_ms)?;
            let start = self.clock.monotonic_ms();
            if self.foreground_slot.is_none()
                && self
                    .context
                    .is_some_and(|ctx| ctx.tier == Tier::Pool && ctx.trigger != "manual_one")
                && !self.state.reserve_low_send(start)
            {
                return Err(first_failure.unwrap_or_else(|| Failure::code_str("deferred")));
            }
            let attempt_deadline = if self.context.is_some() {
                deadline_ms.min(start + if attempt == 1 { 6_000 } else { 7_000 })
            } else {
                deadline_ms
            };
            let mut sent_at = None;
            let response = if self.context.is_some() {
                self.send_with_cancel(
                    &request,
                    "quota",
                    attempt_deadline,
                    cancel,
                    Some(&mut || {
                        sent_at = Some(self.clock.now_unix());
                    }),
                )
            } else {
                let started_at = self.clock.now_unix();
                let response = self.send_request(&request, "quota", attempt_deadline);
                if response.is_ok() {
                    sent_at = Some(started_at);
                }
                response
            };
            last_sent_at = sent_at.or(last_sent_at);
            let response = response
                .and_then(|response| decode_json_response(response, "quota", self.clock.now_unix()))
                .and_then(|raw| {
                    let response_email = raw.str_at("email").unwrap_or("");
                    if raw.str_at("account_id") != Some(account_id)
                        || !response_email.eq_ignore_ascii_case(email)
                    {
                        return Err(Failure::code_str("identity_mismatch").with_phase("quota"));
                    }
                    limits_payload(&raw).and_then(|payload| {
                        normalize_limits(&payload, email, self.clock.now_unix())
                    })?;
                    Ok(raw)
                });
            check_delivery(&self.state.store, path, before, cancel)?;
            let mut failure = match response {
                Ok(mut raw) => {
                    if let Some(stamp) = last_sent_at {
                        raw.set("quota_sent_at", stamp.into());
                    }
                    self.diagnose_attempt(email, round, attempt, start, sent_at.is_some(), None);
                    return Ok(raw);
                }
                Err(failure) => failure,
            };
            failure
                .details
                .set("request_sent", last_sent_at.is_some().into());
            if let Some(stamp) = last_sent_at {
                failure.details.set("quota_sent_at", stamp.into());
            }
            self.diagnose_attempt(
                email,
                round,
                attempt,
                start,
                sent_at.is_some(),
                Some(&failure),
            );
            let delay = 700 + nx_providers::refresh_schedule::spread(&round, 601);
            if self.context.is_none()
                || attempt == 2
                || !retryable_primary(&failure)
                || self.clock.monotonic_ms().saturating_add(delay + 1) >= deadline_ms
            {
                return Err(failure);
            }
            let until = self.clock.monotonic_ms().saturating_add(delay);
            while self.clock.monotonic_ms() < until {
                if cancel.is_some_and(CancelFlag::is_cancelled) {
                    return Err(Failure::code_str("cancelled").with_phase("quota"));
                }
                self.clock
                    .wait_ms(until.saturating_sub(self.clock.monotonic_ms()).min(25));
            }
            first_failure = Some(failure);
        }
        unreachable!("primary query uses at most two attempts")
    }

    fn run_flight<F>(
        &self,
        key: &FlightKey,
        slot: usize,
        deadline_ms: u64,
        cancel: Option<&CancelFlag>,
        work: F,
    ) -> Result<(Json, bool), Failure>
    where
        F: FnOnce() -> Result<Json, Failure>,
    {
        if cancel.is_some_and(CancelFlag::is_cancelled) {
            return Err(Failure::code_str("cancelled").with_phase("policy"));
        }
        loop {
            let (entry, leader) = {
                let mut table = self
                    .state
                    .shared
                    .flights
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if let Some(entry) = table.requests.get(key) {
                    (entry.clone(), false)
                } else if table.occupied[slot] {
                    if cancel.is_some_and(CancelFlag::is_cancelled) {
                        return Err(Failure::code_str("cancelled").with_phase("policy"));
                    }
                    if self.clock.monotonic_ms() >= deadline_ms {
                        return Err(Failure::code_str("deferred").with_phase("policy"));
                    }
                    drop(
                        self.state
                            .shared
                            .available
                            .wait_timeout(table, Duration::from_millis(15))
                            .unwrap_or_else(|e| e.into_inner()),
                    );
                    continue;
                } else {
                    let entry = Arc::new(Flight::new());
                    table.occupied[slot] = true;
                    table.requests.insert(key.clone(), entry.clone());
                    (entry, true)
                }
            };
            if leader {
                let result = work();
                {
                    let mut state = entry
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    state.result = Some(result.clone());
                    state.finished = true;
                }
                {
                    let mut table = self
                        .state
                        .shared
                        .flights
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if table
                        .requests
                        .get(key)
                        .is_some_and(|existing| Arc::ptr_eq(existing, &entry))
                    {
                        table.requests.remove(key);
                    }
                    table.occupied[slot] = false;
                }
                self.state.shared.available.notify_all();
                entry.condvar.notify_all();
                return result.map(|value| (value, false));
            }
            let result = loop {
                if cancel.is_some_and(CancelFlag::is_cancelled) {
                    return Err(Failure::code_str("cancelled").with_phase("policy"));
                }
                let now = self.clock.monotonic_ms();
                if now >= deadline_ms {
                    return Err(Failure::code_str("deferred").with_phase("policy"));
                }
                let mut state = entry
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if state.finished {
                    break state.result.clone().unwrap_or_else(|| {
                        Err(Failure::code_str("unexpected").with_phase("quota"))
                    });
                }
                let remaining = deadline_ms.saturating_sub(now).clamp(1, 50);
                let (next, _) = entry
                    .condvar
                    .wait_timeout(state, std::time::Duration::from_millis(remaining))
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state = next;
                if state.finished {
                    break state.result.clone().unwrap_or_else(|| {
                        Err(Failure::code_str("unexpected").with_phase("quota"))
                    });
                }
            };
            match result {
                Ok(value) => return Ok((value, true)),
                Err(failure)
                    if (failure.is_cancelled() || failure.code.as_str() == Some("deferred"))
                        && !cancel.is_some_and(CancelFlag::is_cancelled) =>
                {
                    continue;
                }
                Err(failure) => return Err(failure),
            }
        }
    }

    fn http_get_json(
        &self,
        endpoint: &str,
        token: &str,
        account_id: &str,
        deadline_ms: u64,
    ) -> Result<Json, Failure> {
        let phase = endpoint_phase(endpoint);
        if !matches!(
            endpoint,
            PRIMARY_ENDPOINT | PROFILE_ENDPOINT | RESET_DETAIL_ENDPOINT
        ) {
            return Err(Failure::code_str("schema").with_phase(phase));
        }
        let request = HttpRequest {
            method: "GET".to_owned(),
            url: format!("{BASE_URL}{endpoint}"),
            headers: quota_headers(token, account_id),
            body: Vec::new(),
        };
        let response = self.send_request(&request, phase, deadline_ms)?;
        decode_json_response(response, phase, self.clock.now_unix())
    }

    fn send_request(
        &self,
        request: &HttpRequest,
        phase: &str,
        deadline_ms: u64,
    ) -> Result<HttpResponse, Failure> {
        self.send_with_cancel(request, phase, deadline_ms, None, None)
    }

    fn send_with_cancel(
        &self,
        request: &HttpRequest,
        phase: &str,
        deadline_ms: u64,
        cancel: Option<&CancelFlag>,
        on_send: Option<&mut dyn FnMut()>,
    ) -> Result<HttpResponse, Failure> {
        let now = self.clock.monotonic_ms();
        if now >= deadline_ms {
            return Err(Failure::code_str("timeout").with_phase(phase));
        }
        let remaining_ms = deadline_ms.saturating_sub(now).max(1);
        let started = self.clock.monotonic_ms();
        nx_providers::proxy::take_mode();
        let response = if let Some(on_send) = on_send {
            self.http.send_quota(request, remaining_ms, cancel, on_send)
        } else {
            self.http.send_with_timeout(request, remaining_ms)
        };
        if let Some(mode) = nx_providers::proxy::take_mode() {
            crate::service::diagnostics::append(
                &self.state.store,
                &Json::object([
                    ("phase", phase.into()),
                    ("proxy_mode", mode.label().into()),
                    (
                        "result",
                        response
                            .as_ref()
                            .map_or("connection_failed".into(), |reply| {
                                i64::from(reply.status).into()
                            }),
                    ),
                    ("timestamp", self.clock.now_unix().into()),
                ]),
            );
        }
        let response = response.map_err(|error| {
            let (code, transport) = match error {
                PortError::Timeout => ("timeout", "timeout"),
                PortError::Unavailable | PortError::Io(_) => ("network", "connection_error"),
                PortError::Transport(crate::ports::TransportError::Certificate) => {
                    ("tls_certificate", "tls_certificate")
                }
                PortError::Transport(error) => ("network", error.code()),
                PortError::Invalid(_) => ("schema", "http_protocol"),
                PortError::Cancelled => ("cancelled", "cancelled"),
            };
            Failure::code_str(code).with_details(Json::object([
                ("phase", Json::from(phase)),
                ("transport_error", Json::from(transport)),
                (
                    "timeout_ms",
                    Json::Int(i64::try_from(remaining_ms).unwrap_or(i64::MAX)),
                ),
                (
                    "elapsed_ms",
                    Json::Int(self.clock.monotonic_ms().saturating_sub(started) as i64),
                ),
            ]))
        })?;
        if self.clock.monotonic_ms() >= deadline_ms
            && phase != RENEWAL_PHASE
            && !matches!(response.status, 401 | 429)
        {
            let mut failure = Failure::code_str("timeout").with_phase(phase);
            failure.details.set("transport_error", "timeout".into());
            return Err(failure);
        }
        Ok(response)
    }

    fn diagnose_attempt(
        &self,
        email: &str,
        round: i64,
        attempt: i64,
        start: u64,
        request_sent: bool,
        failure: Option<&Failure>,
    ) {
        let Some(context) = self.context else { return };
        let mut row = Json::object([
            ("round", round.into()),
            ("attempt", attempt.into()),
            ("request_sent", request_sent.into()),
            (
                "elapsed_ms",
                (self.clock.monotonic_ms().saturating_sub(start) as i64).into(),
            ),
            ("phase", "quota".into()),
            (
                "result",
                failure.map_or("ok".into(), |failure| failure.code.clone()),
            ),
        ]);
        if let Some(transport) = failure
            .and_then(|f| f.details.str_at("transport_error"))
            .filter(|code| valid_transport_error(code))
        {
            row.set("transport_error", transport.into());
        }
        self.state.diagnose(email, context, row);
    }

    pub fn verify_candidate(
        &self,
        email: &str,
        expected_id: &str,
        raw: &[u8],
        cancel: &CancelFlag,
    ) -> Json {
        let now_i = self.clock.now_unix();
        let Ok((who, workspace)) = strict_login_identity(raw) else {
            return candidate_failure("identity_mismatch", None);
        };
        if !who.eq_ignore_ascii_case(email) || workspace != expected_id {
            return candidate_failure("identity_mismatch", None);
        }
        let Ok(document) = credential_document(raw) else {
            return candidate_failure("identity_mismatch", None);
        };
        if document.access_token.trim().is_empty() {
            return candidate_failure("reauth_required", None);
        }
        if cancel.is_cancelled() {
            return candidate_failure("cancelled", None);
        }
        let timeout_seconds = query_timeout(&self.state.store);
        let deadline_ms = self
            .clock
            .monotonic_ms()
            .saturating_add((timeout_seconds * 1000.0) as u64);
        let response = match self.http_get_json(
            PRIMARY_ENDPOINT,
            &document.access_token,
            &document.account_id,
            deadline_ms,
        ) {
            Ok(value) => value,
            Err(failure) => {
                let retry_at = failure
                    .details
                    .get("retry_after_at")
                    .and_then(Json::as_number);
                return candidate_failure_from_json(failure.code.clone(), retry_at);
            }
        };
        if cancel.is_cancelled() {
            return candidate_failure("cancelled", None);
        }
        let response_account = response.get("account_id").and_then(Json::as_str);
        let response_email = response.get("email").and_then(Json::as_str).unwrap_or("");
        if response_account != Some(document.account_id.as_str())
            || !response_email.eq_ignore_ascii_case(email)
        {
            return candidate_failure("identity_mismatch", None);
        }
        let payload = match limits_payload(&response) {
            Ok(payload) => payload,
            Err(failure) => return candidate_failure_from_json(failure.code, None),
        };
        match normalize_limits(&payload, email, now_i) {
            Ok(mut result) => {
                result.set("identity_verified", Json::Bool(true));
                result.set("retry_at", Json::Null);
                result
            }
            Err(failure) => candidate_failure_from_json(failure.code, None),
        }
    }

    pub fn consume_reset(&self, email: &str, credit_id: &str, request_id: &str) -> Json {
        let now_i = self.clock.now_unix();
        if credit_id.is_empty() || credit_id.chars().count() > 256 {
            return reset_error("reset_credit", "请刷新重置详情后再使用");
        }
        let Some(mut request_id) = normalize_uuid(request_id) else {
            return reset_error("reset_request", "重置确认已失效，请重新确认");
        };
        let store = &self.state.store;
        let current = store.current_account();
        let path = if current
            .as_deref()
            .is_some_and(|value| value.eq_ignore_ascii_case(email))
        {
            store.auth_path().to_path_buf()
        } else {
            match store.snapshot_path(email) {
                Ok(path) => path,
                Err(_) => {
                    return reset_error("identity_mismatch", "账号本地登录信息不完整，请重新登录")
                }
            }
        };
        let (raw, original_fp) = match store.read_credential_file_with_fingerprint(&path) {
            Ok(value) => value,
            Err(_) => {
                return reset_error("identity_mismatch", "账号本地登录信息不完整，请重新登录")
            }
        };
        let document = match credential_document(&raw) {
            Ok(document) => document,
            Err(_) => {
                return reset_error("identity_mismatch", "账号本地登录信息不完整，请重新登录")
            }
        };
        let Ok((who, workspace)) = strict_login_identity(&raw) else {
            return reset_error("identity_mismatch", "账号本地登录信息不完整，请重新登录");
        };
        if !who.eq_ignore_ascii_case(email)
            || workspace.trim().is_empty()
            || document.workspace != workspace
            || document.account_id != workspace
            || document.access_token.trim().is_empty()
        {
            return reset_error("identity_mismatch", "账号本地登录信息不完整，请重新登录");
        }
        let key = credential_identity_key(&raw, email).unwrap_or_default();
        if key.is_empty() {
            return reset_error("identity_mismatch", "账号本地登录信息不完整，请重新登录");
        }
        let attempt_id = nx_vault::random_hex(16);
        let (previous, other_pending) = match with_reset_records_lock(store, |records_path| {
            let records = read_reset_records(records_path)?;
            let previous = records.get(key.as_str()).cloned().unwrap_or(Json::Null);
            let other_pending = records.as_object().is_some_and(|entries| {
                entries.iter().any(|(record_key, record)| {
                    record_key != &key && record.str_at("status") == Some("pending")
                })
            });
            Ok((previous, other_pending))
        }) {
            Ok(value) => value,
            Err(error) => return reset_error("reset_state", &error),
        };
        if previous.str_at("status") == Some("complete")
            && previous.str_at("request_id") == Some(request_id.as_str())
        {
            if previous.str_at("credit_id") != Some(credit_id) {
                return reset_error("reset_request", "重置确认与所选次数不匹配");
            }
            let outcome = previous.str_at("outcome").unwrap_or("reset").to_owned();
            return reset_success(&outcome);
        }
        let retrying = previous.str_at("status") == Some("pending");
        if other_pending {
            return reset_error(
                "reset_pending",
                "另一个账号有未确认的重置结果，请先恢复该账号后点击重试",
            );
        }
        if retrying {
            if previous.str_at("credit_id") != Some(credit_id) {
                return reset_error("reset_pending", "请先重试上一次尚未确认的重置");
            }
            if let Some(stored) = previous.str_at("request_id") {
                request_id = stored.to_owned();
            } else {
                return reset_error("reset_state", "重置记录无法读取，请检查本地文件");
            }
        }
        let timeout_seconds = query_timeout(store);
        let deadline_ms = self
            .clock
            .monotonic_ms()
            .saturating_add((timeout_seconds * 1000.0) as u64);
        let bank = match self.reset_read(
            email,
            &path,
            &original_fp,
            &document.access_token,
            &document.account_id,
            deadline_ms,
            now_i,
        ) {
            Ok(bank) => bank,
            Err(failure) => {
                let code = failure.error_code.clone();
                let message = failure.message;
                return reset_error_json(code, &message);
            }
        };
        self.state.notify_reset_sync("reset_read_done");
        if !retrying {
            let available = bank
                .get("credits")
                .and_then(Json::as_array)
                .is_some_and(|rows| {
                    rows.iter().any(|row| {
                        row.str_at("id") == Some(credit_id)
                            && row.str_at("status") == Some("available")
                    })
                });
            if !available {
                return reset_error("reset_credit", "这次重置已不可用，请刷新详情");
            }
        }
        let decision = match with_reset_records_lock(store, |records_path| {
            let mut records = read_reset_records(records_path)?;
            let current_previous = records.get(key.as_str()).cloned().unwrap_or(Json::Null);
            if current_previous.str_at("status") == Some("complete")
                && current_previous.str_at("request_id") == Some(request_id.as_str())
            {
                if current_previous.str_at("credit_id") != Some(credit_id) {
                    return Ok(PendingDecision::RequestMismatch);
                }
                let outcome = current_previous
                    .str_at("outcome")
                    .unwrap_or("reset")
                    .to_owned();
                return Ok(PendingDecision::Complete(outcome));
            }
            let other_pending = records.as_object().is_some_and(|entries| {
                entries.iter().any(|(record_key, record)| {
                    record_key != &key && record.str_at("status") == Some("pending")
                })
            });
            if other_pending {
                return Ok(PendingDecision::Blocked);
            }
            if current_previous.str_at("status") == Some("pending") {
                if current_previous.str_at("credit_id") != Some(credit_id) {
                    return Ok(PendingDecision::Blocked);
                }
                let stored = current_previous
                    .str_at("request_id")
                    .ok_or_else(|| "重置记录无法读取，请检查本地文件".to_owned())?
                    .to_owned();
                // Claim ownership of the reused pending record before any
                // dispatch so the original creator can never delete it.
                let mut record = current_previous;
                record.set("owner", Json::from(attempt_id.clone()));
                records.set(key.as_str(), record);
                write_reset_records(records_path, &records)?;
                self.state.notify_reset_sync("ownership_transferred");
                return Ok(PendingDecision::Post {
                    request_id: stored,
                    created: false,
                });
            }
            let record = Json::object([
                ("credit_id", Json::from(credit_id)),
                ("request_id", Json::from(request_id.clone())),
                ("status", Json::from("pending")),
                ("at", Json::Int(now_i)),
                ("owner", Json::from(attempt_id.clone())),
            ]);
            records.set(key.as_str(), record);
            write_reset_records(records_path, &records)?;
            Ok(PendingDecision::Post {
                request_id: request_id.clone(),
                created: true,
            })
        }) {
            Ok(value) => value,
            Err(error) => return reset_error("reset_state", &error),
        };
        let (post_request_id, created_pending) = match decision {
            PendingDecision::Post {
                request_id,
                created,
            } => (request_id, created),
            PendingDecision::Complete(outcome) => return reset_success(&outcome),
            PendingDecision::Blocked => {
                return reset_error(
                    "reset_pending",
                    "另一个账号有未确认的重置结果，请先恢复该账号后点击重试",
                )
            }
            PendingDecision::RequestMismatch => {
                return reset_error("reset_request", "重置确认与所选次数不匹配")
            }
        };
        let consume_request = HttpRequest {
            method: "POST".to_owned(),
            url: format!("{BASE_URL}{RESET_CONSUME_ENDPOINT}"),
            headers: {
                let mut headers = quota_headers(&document.access_token, &document.account_id);
                headers.push(("Content-Type".to_owned(), "application/json".to_owned()));
                headers
            },
            body: Json::object([
                ("credit_id", Json::from(credit_id)),
                ("redeem_request_id", Json::from(post_request_id.clone())),
            ])
            .to_compact()
            .unwrap_or_default()
            .into_bytes(),
        };
        self.state.notify_reset_sync("pre_send_check");
        // Re-verify the credential fingerprint immediately before the POST.
        if store.raw_fingerprint(&path).as_deref() != Some(original_fp.as_str()) {
            if created_pending {
                let _ = release_owned_pending_reset(store, &key, &post_request_id, &attempt_id);
            }
            return reset_error("identity_mismatch", "账号信息已变化，请重新打开详情");
        }
        let response = match self.send_request(&consume_request, "reset_credits", deadline_ms) {
            Ok(response) => response,
            Err(_) => return reset_error("reset_uncertain", "重置结果未确认，请点击重试"),
        };
        if (300..400).contains(&response.status) || response.body.len() > MAX_RESPONSE_BYTES {
            return reset_error("reset_uncertain", "重置结果未确认，请点击重试");
        }
        let outcome = Json::parse_bytes(&response.body)
            .ok()
            .and_then(|value| value.str_at("code").map(str::to_owned))
            .filter(|code| RESET_OUTCOMES.contains(&code.as_str()));
        let Some(outcome) = outcome else {
            return reset_error("reset_uncertain", "重置结果未确认，请点击重试");
        };
        // Never deliver a success result once the credential changed before or
        // during delivery, and never ignore the follow-up verification.
        if store.raw_fingerprint(&path).as_deref() != Some(original_fp.as_str()) {
            return reset_error("identity_mismatch", "账号信息已变化，请重新打开详情");
        }
        if let Err(failure) = self.reset_read(
            email,
            &path,
            &original_fp,
            &document.access_token,
            &document.account_id,
            deadline_ms,
            now_i,
        ) {
            if failure.error_code.as_str() == Some("identity_mismatch") {
                return reset_error_json(failure.error_code, &failure.message);
            }
        }
        if store.raw_fingerprint(&path).as_deref() != Some(original_fp.as_str()) {
            return reset_error("identity_mismatch", "账号信息已变化，请重新打开详情");
        }
        if let Err(error) = with_reset_records_lock(store, |records_path| {
            let mut records = read_reset_records(records_path)?;
            let Some(record) = records.get_mut(key.as_str()) else {
                return Err("重置记录无法保存，请检查本地文件".to_owned());
            };
            if record.str_at("request_id") != Some(post_request_id.as_str()) {
                return Err("重置记录无法保存，请检查本地文件".to_owned());
            }
            record.set("status", Json::from("complete"));
            record.set("outcome", Json::from(outcome.clone()));
            write_reset_records(records_path, &records)
        }) {
            return reset_error("reset_state", &error);
        }
        reset_success(&outcome)
    }

    #[allow(clippy::too_many_arguments)]
    fn reset_read(
        &self,
        email: &str,
        path: &Path,
        expected_fingerprint: &str,
        token: &str,
        account_id: &str,
        deadline_ms: u64,
        now_i: i64,
    ) -> Result<Json, ResetReadError> {
        let usage = self
            .http_get_json(PRIMARY_ENDPOINT, token, account_id, deadline_ms)
            .map_err(|failure| ResetReadError {
                error_code: failure.code,
                message: message_for_code_placeholder(),
            })?;
        if usage.get("account_id").and_then(Json::as_str) != Some(account_id)
            || !usage
                .get("email")
                .and_then(Json::as_str)
                .is_some_and(|value| value.eq_ignore_ascii_case(email))
        {
            return Err(ResetReadError {
                error_code: Json::from("identity_mismatch"),
                message: "查询账号身份不匹配".to_owned(),
            });
        }
        if self.state.store.raw_fingerprint(path).as_deref() != Some(expected_fingerprint) {
            return Err(ResetReadError {
                error_code: Json::from("identity_mismatch"),
                message: "账号信息已变化，请重新打开详情".to_owned(),
            });
        }
        let payload = limits_payload(&usage).map_err(|failure| ResetReadError {
            error_code: failure.code,
            message: "账号信息已变化，请重新打开详情".to_owned(),
        })?;
        let bank_raw = self
            .http_get_json(RESET_DETAIL_ENDPOINT, token, account_id, deadline_ms)
            .map_err(|failure| ResetReadError {
                error_code: failure.code,
                message: "账号信息已变化，请重新打开详情".to_owned(),
            })?;
        let bank = reset_payload(&bank_raw);
        let mut with_bank = payload;
        with_bank.set("rateLimitResetCredits", bank.clone());
        let value =
            normalize_limits(&with_bank, email, now_i).map_err(|failure| ResetReadError {
                error_code: failure.code,
                message: "账号信息已变化，请重新打开详情".to_owned(),
            })?;
        if value.bool_at("ok") != Some(true)
            || self.state.store.raw_fingerprint(path).as_deref() != Some(expected_fingerprint)
        {
            return Err(ResetReadError {
                error_code: Json::from("identity_mismatch"),
                message: "账号信息已变化，请重新打开详情".to_owned(),
            });
        }
        Ok(bank)
    }
}

impl<H: HttpPort + ?Sized, C: Clock + ?Sized> CandidateVerifier for QuotaNet<'_, H, C> {
    fn verify_candidate(
        &self,
        email: &str,
        expected_id: &str,
        raw: &[u8],
        cancel: &CancelFlag,
    ) -> Json {
        QuotaNet::verify_candidate(self, email, expected_id, raw, cancel)
    }

    fn record_login(&self, email: &str, raw: &[u8], checked: &Json) -> Result<(), String> {
        let credential = credential_fingerprint(raw).map_err(|error| error.0)?;
        policy_succeeded(self.state, email, &credential)
            .map_err(|_| "配额状态保存失败".to_owned())?;
        if checked.bool_at("ok") != Some(true) {
            return Ok(());
        }
        let store = &self.state.store;
        let mut state =
            settings::read_state(&store.state_path()).map_err(|_| "配额缓存保存失败".to_owned())?;
        if !matches!(state.get("cache"), Some(Json::Object(_))) {
            state.set(
                "cache",
                Json::object([
                    ("updated", Json::Null),
                    ("current", Json::Null),
                    ("accounts", Json::Array(Vec::new())),
                ]),
            );
        }
        if let Some(cache) = state.get_mut("cache") {
            let mut row = checked.clone();
            row.set(
                "identity_key",
                credential_identity_key(raw, email).map_err(|e| e.0)?.into(),
            );
            row.set("email", Json::from(email));
            cache.set("updated", Json::Int(self.clock.now_unix()));
            if !matches!(cache.get("accounts"), Some(Json::Array(_))) {
                cache.set("accounts", Json::Array(Vec::new()));
            }
            if let Some(Json::Array(rows)) = cache.get_mut("accounts") {
                let mut replaced = false;
                for existing in rows.iter_mut() {
                    if existing
                        .str_at("email")
                        .is_some_and(|value| value.eq_ignore_ascii_case(email))
                    {
                        *existing = row.clone();
                        replaced = true;
                        break;
                    }
                }
                if !replaced {
                    rows.push(row);
                }
            }
        }
        settings::write_state(&store.state_path(), &state)
            .map_err(|_| "配额缓存保存失败".to_owned())
    }
}

struct ResetReadError {
    error_code: Json,
    message: String,
}

#[derive(Clone, Default)]
struct PolicyEntry {
    credential: String,
    error_code: Option<Json>,
    paused: bool,
    attempts: i64,
    retry_at: f64,
    updated_at: f64,
    phase: Option<String>,
    http_status: Option<i64>,
    request_id: Option<String>,
    server_error_code: Option<String>,
    transport_error: Option<String>,
    timeout_ms: Option<i64>,
    elapsed_ms: Option<i64>,
}

#[derive(Clone, Default)]
struct NetworkPolicy {
    retry_at: f64,
    attempts: i64,
    recent: BTreeMap<String, f64>,
}

#[derive(Clone, Default)]
struct PolicyData {
    accounts: BTreeMap<String, PolicyEntry>,
    network: NetworkPolicy,
    service_retry_at: f64,
}

struct PolicyStatus {
    ready: bool,
    paused: bool,
    retry_at: Option<f64>,
    error_code: Option<Json>,
    details: PolicyEntry,
}

impl PolicyStatus {
    fn details_json(&self) -> Json {
        let mut object = Json::Object(Vec::new());
        if let Some(phase) = self.details.phase.as_deref() {
            object.set("phase", Json::from(phase));
        }
        if let Some(status) = self.details.http_status {
            object.set("http_status", Json::Int(status));
        }
        if let Some(request) = self.details.request_id.as_deref() {
            object.set("request_id", Json::from(request));
        }
        if let Some(code) = self.details.server_error_code.as_deref() {
            object.set("server_error_code", Json::from(code));
        }
        if let Some(transport) = self.details.transport_error.as_deref() {
            object.set("transport_error", Json::from(transport));
        }
        if let Some(timeout) = self.details.timeout_ms {
            object.set("timeout_ms", Json::Int(timeout));
        }
        if let Some(elapsed) = self.details.elapsed_ms {
            object.set("elapsed_ms", Json::Int(elapsed));
        }
        object
    }
}

static POLICY_LOCK: Mutex<()> = Mutex::new(());

fn is_hex64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn account_key(email: &str, scope: &str) -> String {
    let prefix = match scope {
        "reset_credits" => "query:reset_credits:",
        "quota_high" | "quota_probe" => "query:quota_high:",
        "quota_low" => "query:quota_low:",
        "quota_manual" => "query:quota_manual:",
        _ => "query:",
    };
    nx_vault::sha256::digest_hex(format!("{prefix}{}", email.to_lowercase()).as_bytes())
}

fn policy_path(store: &Store) -> PathBuf {
    store.data_dir().join("query-policy.json")
}

fn valid_safe_code(value: Option<&Json>) -> Json {
    match value {
        Some(Json::Int(number)) if (100..=599).contains(number) => Json::Int(*number),
        Some(Json::Str(text))
            if LOCAL_CODES.contains(&text.as_str()) || text == "reset_uncertain" =>
        {
            Json::from(text)
        }
        _ => Json::from("unexpected"),
    }
}

fn number_or_zero(value: Option<&Json>) -> f64 {
    value
        .and_then(Json::as_number)
        .filter(|number| (0.0..=253_402_300_799.0).contains(number))
        .unwrap_or(0.0)
}

fn read_policy(store: &Store) -> Result<PolicyData, String> {
    let path = policy_path(store);
    let raw = match fs::read(&path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(PolicyData::default())
        }
        Err(_) => return Err("query policy unavailable".to_owned()),
    };
    if raw.len() > MAX_POLICY_BYTES {
        return Err("query policy too large".to_owned());
    }
    let document = Json::parse_bytes(&raw).map_err(|_| "invalid query policy".to_owned())?;
    if document.int_at("version") != Some(1) {
        return Err("invalid query policy".to_owned());
    }
    let accounts = document
        .get("accounts")
        .and_then(Json::as_object)
        .ok_or_else(|| "invalid query policy".to_owned())?;
    let mut data = PolicyData::default();
    for (key, record) in accounts {
        if !is_hex64(key) || record.as_object().is_none() {
            continue;
        }
        let Some(credential) = record.str_at("credential") else {
            continue;
        };
        if !is_hex64(credential) {
            continue;
        }
        let code = valid_safe_code(record.get("error_code"));
        let mut entry = PolicyEntry {
            credential: credential.to_owned(),
            error_code: Some(code.clone()),
            paused: record.bool_at("paused") == Some(true),
            attempts: number_or_zero(record.get("attempts")).clamp(0.0, 20.0) as i64,
            retry_at: number_or_zero(record.get("retry_at")),
            updated_at: number_or_zero(record.get("updated_at")),
            phase: allowed_phase(record.str_at("phase")).map(str::to_owned),
            http_status: record
                .int_at("http_status")
                .filter(|value| (100..=599).contains(value)),
            request_id: record
                .str_at("request_id")
                .filter(|value| valid_request_id(value))
                .map(str::to_owned),
            server_error_code: record
                .str_at("server_error_code")
                .filter(|value| SERVER_CODES.contains(value))
                .map(str::to_owned),
            transport_error: record
                .str_at("transport_error")
                .filter(|value| valid_transport_error(value))
                .map(str::to_owned),
            timeout_ms: record
                .int_at("timeout_ms")
                .filter(|value| (0..=600_000).contains(value)),
            elapsed_ms: record
                .int_at("elapsed_ms")
                .filter(|value| (0..=600_000).contains(value)),
        };
        if matches!(code.as_str(), Some("network" | "timeout")) {
            entry.retry_at = entry.retry_at.min(entry.updated_at + NETWORK_RETRY_SECONDS);
        }
        data.accounts.insert(key.clone(), entry);
    }
    let mut network = NetworkPolicy::default();
    if let Some(source) = document.get("network").and_then(Json::as_object) {
        let mut raw_network = Json::Object(source.to_vec());
        let recent = raw_network
            .get("recent")
            .and_then(Json::as_object)
            .map(|entries| {
                entries
                    .iter()
                    .filter(|(key, _)| is_hex64(key))
                    .map(|(key, value)| (key.clone(), number_or_zero(Some(value))))
                    .collect::<BTreeMap<String, f64>>()
            })
            .unwrap_or_default();
        let recent_max = recent.values().copied().fold(0.0f64, f64::max);
        network.retry_at = number_or_zero(raw_network.get("retry_at"))
            .min((recent_max + NETWORK_RETRY_SECONDS).ceil());
        network.attempts = number_or_zero(raw_network.get("attempts")).clamp(0.0, 20.0) as i64;
        network.recent = recent;
        raw_network.remove("recent");
    }
    data.network = network;
    data.service_retry_at = number_or_zero(document.get("service_retry_at"));
    Ok(data)
}

fn allowed_phase(value: Option<&str>) -> Option<&str> {
    match value {
        Some(
            "credentials" | "quota" | "usage" | "reset_credits" | "subscription" | "policy"
            | RENEWAL_PHASE,
        ) => value,
        _ => None,
    }
}

fn valid_transport_error(value: &str) -> bool {
    matches!(
        value,
        "timeout"
            | "dns"
            | "tls_certificate"
            | "tls"
            | "connection_refused"
            | "connection_reset"
            | "connection_closed"
            | "incomplete_response"
            | "http_protocol"
            | "connection_error"
    )
}

fn valid_request_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 96
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn write_policy(store: &Store, data: &PolicyData) -> Result<(), String> {
    let mut rows: Vec<(&String, &PolicyEntry)> = data.accounts.iter().collect();
    if rows.len() > 512 {
        rows.sort_by(|left, right| right.1.updated_at.total_cmp(&left.1.updated_at));
        rows.truncate(512);
    }
    let mut accounts = Json::Object(Vec::new());
    for (key, entry) in rows {
        let mut object = Json::object([
            ("credential", Json::from(entry.credential.clone())),
            (
                "error_code",
                entry
                    .error_code
                    .clone()
                    .unwrap_or_else(|| Json::from("unexpected")),
            ),
            ("paused", Json::Bool(entry.paused)),
            ("attempts", Json::Int(entry.attempts)),
            ("retry_at", number_json(entry.retry_at)),
            ("updated_at", number_json(entry.updated_at)),
        ]);
        if let Some(phase) = entry.phase.as_deref() {
            object.set("phase", Json::from(phase));
        }
        if let Some(http_status) = entry.http_status {
            object.set("http_status", Json::Int(http_status));
        }
        if let Some(request_id) = entry.request_id.as_deref() {
            object.set("request_id", Json::from(request_id));
        }
        if let Some(code) = entry.server_error_code.as_deref() {
            object.set("server_error_code", Json::from(code));
        }
        if let Some(transport) = entry.transport_error.as_deref() {
            object.set("transport_error", Json::from(transport));
        }
        if let Some(timeout) = entry.timeout_ms {
            object.set("timeout_ms", Json::Int(timeout));
        }
        if let Some(elapsed) = entry.elapsed_ms {
            object.set("elapsed_ms", Json::Int(elapsed));
        }
        accounts.set(key, object);
    }
    let recent = data
        .network
        .recent
        .iter()
        .map(|(key, value)| (key.clone(), number_json(*value)))
        .collect::<Vec<_>>();
    let document = Json::object([
        ("version", Json::Int(1)),
        ("service_retry_at", number_json(data.service_retry_at)),
        ("accounts", accounts),
        (
            "network",
            Json::object([
                ("retry_at", number_json(data.network.retry_at)),
                ("attempts", Json::Int(data.network.attempts)),
                ("recent", Json::object(recent)),
            ]),
        ),
    ]);
    let bytes = document
        .to_compact()
        .map_err(|_| "query policy unavailable".to_owned())?;
    fs::create_dir_all(store.data_dir()).map_err(|_| "query policy unavailable".to_owned())?;
    atomic::atomic_replace(&policy_path(store), bytes.as_bytes(), false)
        .map_err(|_| "query policy unavailable".to_owned())
}

fn policy_status_from_data(
    state: &QuotaState,
    data: &PolicyData,
    now: f64,
    email: &str,
    credential: &str,
    consume: bool,
    scope: &str,
) -> PolicyStatus {
    let key = account_key(email, scope);
    let quota_scope = matches!(
        scope,
        "quota_high" | "quota_low" | "quota_probe" | "quota_manual"
    );
    let applies = |entry: &PolicyEntry| {
        entry.credential == credential
            && !(quota_scope
                && entry.error_code == Some(Json::Int(403))
                && (scope == "quota_manual"
                    || now >= entry.updated_at + QUOTA_FORBIDDEN_RETRY_SECONDS))
    };
    let universal = data
        .accounts
        .get(&account_key(email, "account"))
        .filter(|entry| {
            applies(entry)
                && (entry.paused
                    || entry.error_code == Some(Json::Int(429)) && entry.retry_at > now)
        });
    let entry = universal
        .filter(|_| quota_scope)
        .or_else(|| data.accounts.get(&key).filter(|entry| applies(entry)))
        .cloned()
        .unwrap_or_default();
    let probe = scope == "quota_probe"
        && entry.error_code.as_ref().is_some_and(|code| {
            matches!(code.as_str(), Some("network" | "timeout"))
                || code
                    .as_i64()
                    .is_some_and(|status| (502..=504).contains(&status))
        });
    let mut ready = !entry.paused && (entry.retry_at <= now || probe);
    let mut error_code = entry.error_code.clone();
    let mut retry_at = if entry.retry_at > 0.0 {
        Some(entry.retry_at)
    } else if quota_scope && entry.paused && entry.error_code == Some(Json::Int(403)) {
        Some(entry.updated_at + QUOTA_FORBIDDEN_RETRY_SECONDS)
    } else {
        None
    };
    let mut paused = entry.paused;
    let mut details = entry.clone();
    if data.service_retry_at > now && !paused {
        details.phase = Some("policy".to_owned());
        return PolicyStatus {
            ready: false,
            paused: false,
            retry_at: Some(data.service_retry_at),
            error_code: Some(429.into()),
            details,
        };
    }
    let global_retry = if scope == "account" {
        data.network.retry_at
    } else {
        0.0
    };
    if global_retry > now && ready {
        let mut probes = state
            .probes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if probes.contains(&key) {
            if consume {
                probes.remove(&key);
            }
        } else {
            error_code = Some(Json::from("network"));
            ready = false;
            retry_at = Some(global_retry);
            details.phase = Some("policy".to_owned());
            paused = false;
        }
    } else if global_retry > now && !paused {
        retry_at = Some(retry_at.unwrap_or(0.0).max(global_retry));
    }
    PolicyStatus {
        ready,
        paused,
        retry_at,
        error_code,
        details,
    }
}

fn policy_status(
    state: &QuotaState,
    now: f64,
    email: &str,
    credential: &str,
    consume: bool,
    scope: &str,
) -> Result<PolicyStatus, String> {
    let _guard = POLICY_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let data = read_policy(&state.store)?;
    Ok(policy_status_from_data(
        state, &data, now, email, credential, consume, scope,
    ))
}

pub(crate) fn diagnostic_policy(
    state: &QuotaState,
    now: i64,
    accounts: &[(String, Option<String>)],
) -> (Json, Vec<Json>) {
    let _guard = POLICY_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let present = policy_path(&state.store).is_file();
    let Ok(data) = read_policy(&state.store) else {
        return (
            Json::object([("present", present.into()), ("readable", false.into())]),
            vec![Json::Null; accounts.len()],
        );
    };
    let remaining = |retry: f64| (retry - now as f64).ceil().max(0.0) as i64;
    let summary = Json::object([
        ("present", present.into()),
        ("readable", true.into()),
        ("entry_count", (data.accounts.len() as i64).into()),
        (
            "service_retry_in_seconds",
            remaining(data.service_retry_at).into(),
        ),
        (
            "network_retry_in_seconds",
            remaining(data.network.retry_at).into(),
        ),
    ]);
    let rows = accounts
        .iter()
        .map(|(email, fingerprint)| {
            let Some(fingerprint) = fingerprint else {
                return Json::Null;
            };
            Json::object(
                [
                    ("high", "quota_high"),
                    ("low", "quota_low"),
                    ("manual", "quota_manual"),
                ]
                .map(|(label, scope)| {
                    let status = policy_status_from_data(
                        state,
                        &data,
                        now as f64,
                        email,
                        fingerprint,
                        false,
                        scope,
                    );
                    (
                        label,
                        Json::object([
                            ("paused", status.paused.into()),
                            ("policy_short_circuit", (!status.ready).into()),
                            (
                                "reason",
                                status
                                    .error_code
                                    .as_ref()
                                    .map_or(Json::Null, |code| valid_safe_code(Some(code))),
                            ),
                            (
                                "retry_in_seconds",
                                status
                                    .retry_at
                                    .map_or(Json::Null, |time| remaining(time).into()),
                            ),
                        ]),
                    )
                }),
            )
        })
        .collect();
    (summary, rows)
}

fn is_transient_code(code: &Json) -> bool {
    match code {
        Json::Str(value) => matches!(
            value.as_str(),
            "network"
                | "timeout"
                | "429"
                | "schema"
                | "response_too_large"
                | "500"
                | "502"
                | "503"
                | "504"
        ),
        Json::Int(value) => *value == 429 || (500..=599).contains(value),
        Json::Float(value) => *value == 429.0 || (500.0..=599.0).contains(value),
        _ => false,
    }
}

fn policy_failed(
    state: &QuotaState,
    now: f64,
    email: &str,
    credential: &str,
    code: &Json,
    details: &Json,
    scope: &str,
) -> Result<PolicyStatus, String> {
    let _guard = POLICY_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut data = read_policy(&state.store)?;
    let key = account_key(email, scope);
    let old = data.accounts.get(&key).cloned().unwrap_or_default();
    let same = old.credential == credential && old.error_code.as_ref() == Some(code);
    let attempts = if same { (old.attempts + 1).min(20) } else { 1 };
    let paused = code.as_str() == Some("reauth_required") || code == &Json::Int(403);
    let transient = is_transient_code(code);
    if !paused && !transient {
        let mut entry = PolicyEntry {
            credential: credential.to_owned(),
            error_code: Some(code.clone()),
            paused: false,
            attempts,
            retry_at: 0.0,
            updated_at: now,
            ..PolicyEntry::default()
        };
        entry.phase = details
            .str_at("phase")
            .and_then(|value| allowed_phase(Some(value)))
            .map(str::to_owned);
        let phase = entry.phase.clone();
        let mut status =
            policy_status_from_data(state, &data, now, email, credential, false, scope);
        status.ready = true;
        status.paused = false;
        status.retry_at = None;
        status.error_code = Some(code.clone());
        status.details = entry;
        status.details.phase = phase;
        return Ok(status);
    }
    let mut retry_at = 0.0f64;
    if transient {
        if matches!(code.as_str(), Some("network" | "timeout")) {
            retry_at = (now + NETWORK_RETRY_SECONDS).ceil();
        } else {
            let cap = if code == &Json::Int(429) {
                1800.0
            } else {
                900.0
            };
            let exponent = (attempts - 1).clamp(0, 10) as i32;
            let delay = (60.0 * 2f64.powi(exponent)).min(cap);
            let retry_after = details
                .get("retry_after_at")
                .and_then(Json::as_number)
                .unwrap_or(0.0);
            retry_at = (now + delay).max(retry_after).ceil();
        }
    }
    let entry = PolicyEntry {
        credential: credential.to_owned(),
        error_code: Some(valid_safe_code(Some(code))),
        paused,
        attempts,
        retry_at,
        updated_at: now,
        phase: details
            .str_at("phase")
            .and_then(|value| allowed_phase(Some(value)))
            .map(str::to_owned),
        http_status: details
            .int_at("http_status")
            .filter(|value| (100..=599).contains(value)),
        request_id: details
            .str_at("request_id")
            .filter(|value| valid_request_id(value))
            .map(str::to_owned),
        server_error_code: details
            .str_at("server_error_code")
            .filter(|value| SERVER_CODES.contains(value))
            .map(str::to_owned),
        transport_error: details
            .str_at("transport_error")
            .filter(|value| valid_transport_error(value))
            .map(str::to_owned),
        timeout_ms: details
            .int_at("timeout_ms")
            .filter(|value| (0..=600_000).contains(value)),
        elapsed_ms: details
            .int_at("elapsed_ms")
            .filter(|value| (0..=600_000).contains(value)),
    };
    data.accounts.insert(key.clone(), entry);
    if code == &Json::Int(429) {
        data.service_retry_at = data.service_retry_at.max(retry_at);
    }
    if scope == "account" && matches!(code.as_str(), Some("network" | "timeout")) {
        data.network
            .recent
            .retain(|_, value| *value >= now - 60.0 && *value <= now);
        data.network.recent.insert(key, now);
        if data.network.recent.len() >= 2 || data.network.retry_at > now {
            data.network.attempts = (data.network.attempts + 1).min(20);
            data.network.retry_at = (now + NETWORK_RETRY_SECONDS).ceil();
        }
    }
    write_policy(&state.store, &data)?;
    Ok(policy_status_from_data(
        state, &data, now, email, credential, false, scope,
    ))
}

fn policy_primary_succeeded(
    state: &QuotaState,
    email: &str,
    credential: &str,
    scope: &str,
) -> Result<(), String> {
    if scope == "account" {
        return policy_succeeded(state, email, credential);
    }
    let _guard = POLICY_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut data = read_policy(&state.store)?;
    let key = account_key(email, scope);
    let before = data.accounts.len();
    let quota_keys = ["account", "quota_high", "quota_low", "quota_manual"]
        .map(|scope| account_key(email, scope));
    data.accounts.retain(|candidate, entry| {
        entry.credential != credential
            || (candidate != &key
                && !(entry.error_code == Some(Json::Int(403)) && quota_keys.contains(candidate)))
    });
    if data.accounts.len() != before {
        write_policy(&state.store, &data)?;
    }
    Ok(())
}

fn policy_succeeded(state: &QuotaState, email: &str, _credential: &str) -> Result<(), String> {
    let _guard = POLICY_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut data = read_policy(&state.store)?;
    let key = account_key(email, "account");
    let before_accounts = data.accounts.len();
    let before_network = (data.network.retry_at, data.network.recent.clone());
    data.accounts.retain(|candidate, entry| {
        candidate != &key
            && (entry.error_code.as_ref().is_some_and(|code| {
                code.as_str() != Some("network") && code.as_str() != Some("timeout")
            }) || entry.phase.as_deref() == Some("reset_credits"))
    });
    if data.accounts.len() != before_accounts
        || data.network.retry_at > 0.0
        || !data.network.recent.is_empty()
    {
        data.network = NetworkPolicy::default();
        state
            .probes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        if data.accounts.len() != before_accounts
            || before_network != (data.network.retry_at, data.network.recent.clone())
            || before_network.0 > 0.0
            || !before_network.1.is_empty()
        {
            write_policy(&state.store, &data)?;
        }
    }
    Ok(())
}

pub fn resume_policy(state: &QuotaState, email: &str) -> Result<bool, String> {
    let now = SystemClockShim.now_unix() as f64;
    resume_policy_at(state, email, now)
}

pub fn resume_policy_at(state: &QuotaState, email: &str, now: f64) -> Result<bool, String> {
    let _guard = POLICY_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut data = read_policy(&state.store)?;
    let key = account_key(email, "account");
    if let Some(entry) = data.accounts.get(&key) {
        if entry.error_code.as_ref().and_then(Json::as_str) == Some("reauth_required")
            || (entry.error_code == Some(Json::Int(429)) && entry.retry_at > now)
        {
            return Ok(false);
        }
    }
    data.accounts.remove(&key);
    data.accounts.remove(&account_key(email, "reset_credits"));
    data.accounts.remove(&account_key(email, "quota_high"));
    data.accounts.remove(&account_key(email, "quota_low"));
    data.accounts.remove(&account_key(email, "quota_manual"));
    if data.network.retry_at > now {
        state
            .probes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key);
    }
    write_policy(&state.store, &data)?;
    Ok(true)
}

struct SystemClockShim;
impl SystemClockShim {
    fn now_unix(&self) -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.as_secs() as i64)
            .unwrap_or(0)
    }
}

fn query_timeout(store: &Store) -> f64 {
    settings::read_state(&store.state_path())
        .ok()
        .and_then(|state| {
            state
                .get_path(&["settings", "query_timeout"])
                .and_then(Json::as_i64)
        })
        .filter(|value| (5..=180).contains(value))
        .map_or(DEFAULT_QUERY_TIMEOUT_SECONDS as f64, |value| value as f64)
}

fn quota_headers(token: &str, account_id: &str) -> Vec<(String, String)> {
    vec![
        ("Authorization".to_owned(), format!("Bearer {token}")),
        ("ChatGPT-Account-Id".to_owned(), account_id.to_owned()),
        ("Accept".to_owned(), "application/json".to_owned()),
        (
            "User-Agent".to_owned(),
            format!("ChatGPTnx/{PRODUCT_VERSION}"),
        ),
    ]
}

fn endpoint_phase(endpoint: &str) -> &'static str {
    match endpoint {
        PRIMARY_ENDPOINT => "quota",
        PROFILE_ENDPOINT => "usage",
        RESET_DETAIL_ENDPOINT | RESET_CONSUME_ENDPOINT => "reset_credits",
        _ => "quota",
    }
}

fn check_deadline<C: Clock + ?Sized>(clock: &C, deadline_ms: u64) -> Result<(), Failure> {
    if clock.monotonic_ms() >= deadline_ms {
        Err(Failure::code_str("timeout").with_phase("quota"))
    } else {
        Ok(())
    }
}

fn refresh_token(document: &Json) -> Option<&str> {
    document
        .get_path(&["tokens", "refresh_token"])
        .and_then(Json::as_str)
        .filter(|value| !value.trim().is_empty())
}

fn renewal_failure(mut failure: Failure) -> Failure {
    if !matches!(
        failure.code.as_str(),
        Some("identity_mismatch" | "cancelled" | "deferred")
    ) {
        failure.code = "reauth_required".into();
    }
    failure.with_phase(RENEWAL_PHASE)
}

fn legacy_reauth(status: &PolicyStatus, credential: &[u8]) -> bool {
    status.error_code.as_ref().and_then(Json::as_str) == Some("reauth_required")
        && status.details.phase.as_deref() != Some(RENEWAL_PHASE)
        && credential_document(credential).is_ok_and(|doc| refresh_token(&doc.document).is_some())
}

fn check_delivery(
    store: &Store,
    path: &Path,
    before: &str,
    cancel: Option<&CancelFlag>,
) -> Result<(), Failure> {
    if cancel.is_some_and(CancelFlag::is_cancelled) {
        return Err(Failure::code_str("cancelled").with_phase("quota"));
    }
    if store.raw_fingerprint(path).as_deref() != Some(before) {
        return Err(Failure::code_str("identity_mismatch").with_phase("quota"));
    }
    Ok(())
}

fn fatal_reset_code(code: &Json) -> bool {
    matches!(
        code.as_str(),
        Some("reauth_required" | "identity_mismatch" | "cancelled")
    ) || code == &Json::Int(401)
}

fn number_json(value: f64) -> Json {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
        Json::Int(value as i64)
    } else if value.is_finite() {
        Json::Float(value)
    } else {
        Json::Int(0)
    }
}

fn optional_number(value: Option<f64>) -> Json {
    value.map_or(Json::Null, number_json)
}

fn message_for(code: &Json) -> String {
    match code {
        Json::Str(value) => match value.as_str() {
            "reauth_required" => "登录已失效，请重新登录该账号",
            "network" => "查询连接失败或超时，等待冷却后重试",
            "timeout" => "查询超时，等待冷却后重试",
            "tls_certificate" => "服务器证书校验失败",
            "schema" => "查询结构无法识别",
            "cancelled" => "后台查询已暂停",
            "response_too_large" => "查询响应超过读取上限",
            "missing_snapshot" => "未找到该账号的凭据快照",
            "identity_mismatch" => "本地凭据或查询身份与账号不一致",
            "credential_unreadable" => "本地凭据暂不可读",
            "query_policy_unavailable" => "查询保护状态暂不可读，已暂停查询",
            "reset_uncertain" => "重置结果未确认，请点击重试",
            _ => "查询服务暂时不可用",
        }
        .to_owned(),
        Json::Int(403) => "当前账号无权访问此接口，已暂停查询；可人工恢复".to_owned(),
        Json::Int(429) => "查询过于频繁，等待冷却后重试".to_owned(),
        _ => "查询服务暂时不可用".to_owned(),
    }
}

fn message_for_code_placeholder() -> String {
    "账号信息已变化，请重新打开详情".to_owned()
}

fn decode_json_response(response: HttpResponse, phase: &str, now: i64) -> Result<Json, Failure> {
    if (300..400).contains(&response.status) {
        let mut failure = Failure::new(Json::Int(i64::from(response.status)));
        failure.details = Json::object([
            ("phase", Json::from(phase)),
            ("http_status", Json::Int(i64::from(response.status))),
            ("redirect_rejected", Json::Bool(true)),
        ]);
        return Err(failure);
    }
    if !(200..300).contains(&response.status) {
        let details = http_diagnostics(&response, now, phase);
        let code = if response.status == 401 {
            Json::from("reauth_required")
        } else if (100..=599).contains(&response.status) {
            Json::Int(i64::from(response.status))
        } else {
            Json::from("unexpected")
        };
        return Err(Failure::new(code).with_details(details));
    }
    if response.body.len() > MAX_RESPONSE_BYTES {
        return Err(Failure::code_str("response_too_large").with_phase(phase));
    }
    let value = Json::parse_bytes(&response.body)
        .map_err(|_| Failure::code_str("schema").with_phase(phase))?;
    if !matches!(value, Json::Object(_)) {
        return Err(Failure::code_str("schema").with_phase(phase));
    }
    Ok(value)
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

fn http_diagnostics(response: &HttpResponse, now: i64, phase: &str) -> Json {
    let mut details = Json::object([
        ("phase", Json::from(phase)),
        ("http_status", Json::Int(i64::from(response.status))),
    ]);
    if let Some(request) = header_value(&response.headers, "x-request-id") {
        if valid_request_id(request) {
            details.set("request_id", Json::from(request));
        }
    }
    if response.body.len() <= 16 * 1024 {
        if let Ok(body) = Json::parse_bytes(&response.body) {
            let detail = body.get("error").unwrap_or(&body);
            if let Some(code) = detail.str_at("code") {
                if SERVER_CODES.contains(&code) {
                    details.set("server_error_code", Json::from(code));
                }
            }
        }
    }
    if let Some(value) = header_value(&response.headers, "retry-after") {
        details.set("has_retry_after", true.into());
        let at = std::time::UNIX_EPOCH + Duration::from_secs(now.max(0) as u64);
        if let Some(end) = nx_providers::parse_retry_after(value, at)
            .and_then(|end| end.duration_since(std::time::UNIX_EPOCH).ok())
        {
            details.set("retry_after_at", number_json(end.as_secs_f64().ceil()));
        }
    }
    details
}

fn safe_reason(value: Option<&Json>) -> Option<String> {
    let text = value?.as_str()?.trim().to_lowercase();
    let mut output = String::new();
    for ch in text.chars().take(64) {
        if ch.is_alphanumeric() || matches!(ch, '_' | '.' | ':' | '-') {
            output.push(ch);
        } else {
            output.push('_');
        }
    }
    let cleaned = output
        .split('_')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("_");
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

fn rejection_reason(rate: &Json) -> Option<String> {
    for key in [
        "reason",
        "rejection_reason",
        "blocked_reason",
        "limit_reason",
    ] {
        if let Some(text) = safe_reason(rate.get(key)) {
            return Some(text);
        }
    }
    None
}

fn availability(rate: &Json) -> (Json, Json, Json) {
    let allowed = rate.bool_at("allowed").map_or(Json::Null, Json::Bool);
    let reached = rate.bool_at("limit_reached").map_or(Json::Null, Json::Bool);
    let reason = rejection_reason(rate).map_or(Json::Null, Json::from);
    (allowed, reached, reason)
}

fn limits_payload(raw: &Json) -> Result<Json, Failure> {
    let Some(rate) = raw
        .get("rate_limit")
        .filter(|value| matches!(value, Json::Object(_)))
    else {
        return Err(Failure::code_str("schema").with_phase("quota"));
    };
    let window = |value: Option<&Json>| -> Json {
        let Some(value) = value.filter(|v| !v.is_null()) else {
            return Json::Null;
        };
        if !matches!(value, Json::Object(_)) {
            return Json::Object(Vec::new());
        }
        Json::object([
            (
                "usedPercent",
                value.get("used_percent").cloned().unwrap_or(Json::Null),
            ),
            (
                "windowDurationMins",
                value
                    .get("limit_window_seconds")
                    .and_then(Json::as_number)
                    .map_or(Json::Null, |seconds| number_json(seconds / 60.0)),
            ),
            (
                "resetsAt",
                value.get("reset_at").cloned().unwrap_or(Json::Null),
            ),
        ])
    };
    let credits = match raw.get("credits") {
        Some(value) if matches!(value, Json::Object(_)) => Json::object([
            (
                "hasCredits",
                value.get("has_credits").cloned().unwrap_or(Json::Null),
            ),
            (
                "unlimited",
                value.get("unlimited").cloned().unwrap_or(Json::Null),
            ),
            (
                "balance",
                value.get("balance").cloned().unwrap_or(Json::Null),
            ),
        ]),
        Some(value) => value.clone(),
        None => Json::Null,
    };
    let resets = raw
        .get("rate_limit_reset_credits")
        .filter(|value| matches!(value, Json::Object(_)))
        .map(|value| {
            Json::object([(
                "availableCount",
                value.get("available_count").cloned().unwrap_or(Json::Null),
            )])
        })
        .unwrap_or(Json::Null);
    let (allowed, reached, reason) = availability(rate);
    let rate_limits = Json::object([
        ("limitId", Json::from("codex")),
        (
            "planType",
            raw.get("plan_type").cloned().unwrap_or(Json::Null),
        ),
        ("primary", window(rate.get("primary_window"))),
        ("secondary", window(rate.get("secondary_window"))),
        ("credits", credits),
        ("allowed", allowed),
        ("limitReached", reached),
        ("rejectReason", reason),
    ]);
    Ok(Json::object([
        ("rateLimits", rate_limits),
        ("rateLimitResetCredits", resets),
    ]))
}

fn numeric(value: Option<&Json>, minimum: f64, maximum: Option<f64>) -> Option<f64> {
    let number = value?.as_number()?;
    if !number.is_finite() || number < minimum {
        return None;
    }
    if maximum.is_some_and(|limit| number > limit) {
        return None;
    }
    Some(number)
}

fn duration_label(minutes: f64) -> String {
    if (minutes - 300.0).abs() < f64::EPSILON {
        "5h".to_owned()
    } else if (minutes - 10_080.0).abs() < f64::EPSILON {
        "周".to_owned()
    } else if minutes != 0.0 && (minutes % 1440.0).abs() < f64::EPSILON {
        format!("{}d", (minutes / 1440.0) as i64)
    } else if minutes != 0.0 && (minutes % 60.0).abs() < f64::EPSILON {
        format!("{}h", (minutes / 60.0) as i64)
    } else if minutes != 0.0 {
        format!("{}m", minutes as i64)
    } else {
        "?".to_owned()
    }
}

fn normalize_usage_credits(raw: Option<&Json>) -> Json {
    let Some(raw) = raw else {
        return Json::object([
            ("status", Json::from("not_provided")),
            ("balance", Json::Null),
        ]);
    };
    if !matches!(raw, Json::Object(_)) {
        return Json::object([("status", Json::from("invalid")), ("balance", Json::Null)]);
    }
    if raw.bool_at("unlimited") == Some(true) {
        return Json::object([("status", Json::from("unlimited")), ("balance", Json::Null)]);
    }
    let Some(balance) = raw.get("balance") else {
        return Json::object([
            ("status", Json::from("not_provided")),
            ("balance", Json::Null),
        ]);
    };
    if balance.is_null() {
        return Json::object([
            ("status", Json::from("not_provided")),
            ("balance", Json::Null),
        ]);
    }
    let text = match balance {
        Json::Str(value) => value.trim().to_owned(),
        Json::Int(value) => value.to_string(),
        Json::Float(value) if value.is_finite() => value.to_string(),
        _ => return Json::object([("status", Json::from("invalid")), ("balance", Json::Null)]),
    };
    if text.len() > 80 {
        return Json::object([("status", Json::from("invalid")), ("balance", Json::Null)]);
    }
    let parsed = text.parse::<f64>();
    let Some(number) = parsed.ok() else {
        return Json::object([("status", Json::from("invalid")), ("balance", Json::Null)]);
    };
    if !number.is_finite() || number < 0.0 {
        return Json::object([("status", Json::from("invalid")), ("balance", Json::Null)]);
    }
    let formatted = if text.contains(['e', 'E']) {
        let mut rendered = format!("{number:.12}");
        while rendered.contains('.') && rendered.ends_with('0') {
            rendered.pop();
        }
        if rendered.ends_with('.') {
            rendered.pop();
        }
        rendered
    } else {
        text
    };
    Json::object([
        ("status", Json::from("available")),
        ("balance", Json::from(formatted)),
    ])
}

fn normalize_banked_resets(raw: Option<&Json>) -> Json {
    let Some(raw) = raw.filter(|value| matches!(value, Json::Object(_))) else {
        return Json::Null;
    };
    let Some(count) = raw.get("availableCount").and_then(Json::as_i64) else {
        return Json::Null;
    };
    if count < 0 {
        return Json::Null;
    }
    let rows = match raw.get("credits") {
        None | Some(Json::Null) => None,
        Some(Json::Array(items)) => Some(items.clone()),
        Some(_) => None,
    };
    let items = match rows {
        None => Json::Null,
        Some(rows) => {
            let mut items = Vec::new();
            for row in rows.iter().take(50) {
                if !matches!(row, Json::Object(_)) {
                    continue;
                }
                let expiry = row.get("expiresAt").and_then(timestamp_value);
                let expires_known = row.contains_key("expiresAt")
                    && (row.get("expiresAt").is_some_and(Json::is_null) || expiry.is_some());
                items.push(Json::object([
                    (
                        "id",
                        row.str_at("id")
                            .filter(|value| !value.is_empty() && value.len() <= 256)
                            .map_or(Json::Null, Json::from),
                    ),
                    (
                        "title",
                        row.str_at("title")
                            .map(|value| Json::from(value.chars().take(100).collect::<String>()))
                            .unwrap_or(Json::Null),
                    ),
                    (
                        "description",
                        row.str_at("description")
                            .map(|value| Json::from(value.chars().take(300).collect::<String>()))
                            .unwrap_or(Json::Null),
                    ),
                    (
                        "reset_type",
                        Json::from(
                            if matches!(
                                row.str_at("resetType"),
                                Some("codexRateLimits" | "unknown")
                            ) {
                                row.str_at("resetType").unwrap_or("unknown")
                            } else {
                                "unknown"
                            },
                        ),
                    ),
                    (
                        "status",
                        Json::from(
                            if matches!(
                                row.str_at("status"),
                                Some("available" | "redeeming" | "redeemed")
                            ) {
                                row.str_at("status").unwrap_or("unknown")
                            } else {
                                "unknown"
                            },
                        ),
                    ),
                    (
                        "granted_at",
                        row.get("grantedAt")
                            .and_then(timestamp_value)
                            .map_or(Json::Null, number_json),
                    ),
                    ("expires_at", expiry.map_or(Json::Null, number_json)),
                    ("expires_known", Json::Bool(expires_known)),
                ]));
            }
            Json::Array(items)
        }
    };
    Json::object([("available_count", Json::Int(count)), ("items", items)])
}

fn timestamp_value(value: &Json) -> Option<f64> {
    let number = value.as_number()?;
    if number.is_finite() && number > 0.0 && number <= 253_402_300_799.0 {
        Some(number)
    } else {
        None
    }
}

fn normalize_limits(value: &Json, email: &str, fetched_at: i64) -> Result<Json, Failure> {
    if !matches!(value, Json::Object(_)) {
        return Err(Failure::code_str("schema").with_phase("quota"));
    }
    let primary = value
        .get("rateLimits")
        .filter(|item| matches!(item, Json::Object(_)))
        .cloned()
        .unwrap_or(Json::Object(Vec::new()));
    let by_id = value
        .get("rateLimitsByLimitId")
        .filter(|item| matches!(item, Json::Object(_)))
        .cloned()
        .unwrap_or(Json::Object(Vec::new()));
    let limit = by_id
        .get("codex")
        .filter(|item| matches!(item, Json::Object(_)))
        .cloned()
        .unwrap_or_else(|| primary.clone());
    let mut windows = Vec::new();
    let mut malformed = false;
    for raw in [limit.get("primary"), limit.get("secondary")] {
        let Some(raw) = raw else {
            continue;
        };
        if raw.is_null() {
            continue;
        }
        if !matches!(raw, Json::Object(_)) {
            malformed = true;
            continue;
        }
        let used = numeric(raw.get("usedPercent"), 0.0, Some(100.0));
        let duration = numeric(raw.get("windowDurationMins"), 1.0, None);
        let resets = numeric(raw.get("resetsAt"), 1.0, None);
        let (Some(used), Some(duration), Some(resets)) = (used, duration, resets) else {
            malformed = true;
            continue;
        };
        windows.push(Json::object([
            ("label", Json::from(duration_label(duration))),
            ("duration_mins", number_json(duration)),
            ("used", number_json(used)),
            ("resets_at", number_json(resets)),
        ]));
    }
    if windows.is_empty() || malformed {
        return Err(Failure::code_str("schema").with_phase("quota"));
    }
    let raw_credits = limit.get("credits");
    let credit = normalize_usage_credits(raw_credits);
    let credits_declared = raw_credits
        .filter(|item| matches!(item, Json::Object(_)))
        .and_then(|item| item.bool_at("hasCredits"))
        .map_or(Json::Null, Json::Bool);
    let allowed = limit.bool_at("allowed").map_or(Json::Null, Json::Bool);
    let limit_reached = limit.bool_at("limitReached").map_or(Json::Null, Json::Bool);
    let reject_reason = safe_reason(limit.get("rejectReason")).map_or(Json::Null, Json::from);
    let bucket = limit
        .str_at("limitId")
        .filter(|item| !item.is_empty())
        .unwrap_or("codex")
        .to_owned();
    let mut other_buckets: Vec<String> = by_id
        .as_object()
        .map(|entries| {
            entries
                .iter()
                .filter(|(key, _)| key != &bucket)
                .map(|(key, _)| key.clone())
                .collect()
        })
        .unwrap_or_default();
    other_buckets.sort();
    let plan = limit
        .str_at("planType")
        .filter(|item| !item.is_empty())
        .or_else(|| primary.str_at("planType").filter(|item| !item.is_empty()))
        .unwrap_or("unknown")
        .to_owned();
    let result = Json::object([
        ("email", Json::from(email)),
        ("ok", Json::Bool(true)),
        ("err", Json::Null),
        ("error_code", Json::Null),
        ("plan", Json::from(plan)),
        ("windows", Json::Array(windows)),
        (
            "credits",
            credit.get("balance").cloned().unwrap_or(Json::Null),
        ),
        ("credit_info", credit),
        ("credits_declared", credits_declared),
        ("allowed", allowed),
        ("limit_reached", limit_reached),
        ("reject_reason", reject_reason),
        (
            "banked_resets",
            normalize_banked_resets(value.get("rateLimitResetCredits")),
        ),
        ("bucket", Json::from(bucket)),
        (
            "other_buckets",
            Json::Array(other_buckets.into_iter().map(Json::from).collect()),
        ),
        ("fetched_at", Json::Int(fetched_at)),
    ]);
    let account = nx_vault::quota::AccountQuota::from_json(&result)
        .ok_or_else(|| Failure::code_str("schema").with_phase("quota"))?;
    if !account.windows_complete {
        return Err(Failure::code_str("schema").with_phase("quota"));
    }
    let _ = nx_vault::quota::normalize_quota(&account);
    Ok(result)
}

pub fn quota_snapshot(result: &Json) -> Option<nx_vault::quota::QuotaSnapshot> {
    nx_vault::quota::AccountQuota::from_json(result)
        .map(|account| nx_vault::quota::normalize_quota(&account))
}

fn reset_payload(raw: &Json) -> Json {
    let rows = raw.get("credits").and_then(Json::as_array);
    let credits = rows
        .map(|rows| {
            Json::Array(
                rows.iter()
                    .filter(|row| matches!(row, Json::Object(_)))
                    .map(|row| {
                        let reset_type = if matches!(
                            row.str_at("reset_type"),
                            Some("codex" | "codex_rate_limits" | "codexRateLimits")
                        ) {
                            "codexRateLimits"
                        } else {
                            "unknown"
                        };
                        let mut item = Json::object([
                            ("id", row.get("id").cloned().unwrap_or(Json::Null)),
                            ("title", row.get("title").cloned().unwrap_or(Json::Null)),
                            (
                                "description",
                                row.get("description").cloned().unwrap_or(Json::Null),
                            ),
                            ("resetType", Json::from(reset_type)),
                            ("status", row.get("status").cloned().unwrap_or(Json::Null)),
                            (
                                "grantedAt",
                                row.get("granted_at")
                                    .and_then(timestamp_value)
                                    .map_or(Json::Null, number_json),
                            ),
                        ]);
                        if let Some(expires) = row.get("expires_at") {
                            item.set(
                                "expiresAt",
                                timestamp_value(expires).map_or(Json::Null, number_json),
                            );
                        }
                        item
                    })
                    .collect(),
            )
        })
        .unwrap_or(Json::Null);
    Json::object([
        (
            "availableCount",
            raw.get("available_count").cloned().unwrap_or(Json::Null),
        ),
        ("credits", credits),
    ])
}

fn usage_payload(raw: &Json) -> Result<Json, Failure> {
    let Some(stats) = raw
        .get("stats")
        .filter(|value| matches!(value, Json::Object(_)))
    else {
        return Err(Failure::code_str("schema").with_phase("usage"));
    };
    let stats_error = raw
        .get("metadata")
        .and_then(|metadata| metadata.get("stats_error"))
        .is_some_and(Json::truthy);
    if stats_error {
        return Err(Failure::code_str("schema").with_phase("usage"));
    }
    let mut summary = Json::Object(Vec::new());
    for (camel, snake) in [
        ("lifetimeTokens", "lifetime_tokens"),
        ("peakDailyTokens", "peak_daily_tokens"),
        ("longestRunningTurnSec", "longest_running_turn_sec"),
        ("currentStreakDays", "current_streak_days"),
        ("longestStreakDays", "longest_streak_days"),
    ] {
        summary.set(camel, stats.get(snake).cloned().unwrap_or(Json::Null));
    }
    let buckets = stats
        .get("daily_usage_buckets")
        .and_then(Json::as_array)
        .map(|rows| {
            Json::Array(
                rows.iter()
                    .filter(|row| matches!(row, Json::Object(_)))
                    .map(|row| {
                        Json::object([
                            (
                                "startDate",
                                row.get("start_date").cloned().unwrap_or(Json::Null),
                            ),
                            ("tokens", row.get("tokens").cloned().unwrap_or(Json::Null)),
                        ])
                    })
                    .collect(),
            )
        });
    let mut payload = Json::object([("summary", summary)]);
    payload.set("dailyUsageBuckets", buckets.unwrap_or(Json::Null));
    Ok(payload)
}

fn usage_count(value: Option<&Json>) -> Option<i64> {
    match value? {
        Json::Int(number) if *number >= 0 => Some(*number),
        Json::Str(text) if !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()) => {
            text.parse::<i64>().ok().filter(|number| *number >= 0)
        }
        _ => None,
    }
}

fn usage_wire(value: Option<i64>) -> Json {
    match value {
        None => Json::Null,
        Some(number) if number > 9_007_199_254_740_991 => Json::from(number.to_string()),
        Some(number) => Json::Int(number),
    }
}

fn valid_iso_date(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    let year = text[0..4].parse::<u32>();
    let month = text[5..7].parse::<u32>();
    let day = text[8..10].parse::<u32>();
    let (Ok(year), Ok(month), Ok(day)) = (year, month, day) else {
        return false;
    };
    if !(1..=12).contains(&month) || day == 0 {
        return false;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => 0,
    };
    day <= max_day
}

fn normalize_usage(payload: &Json, fetched_at: i64) -> Result<Json, Failure> {
    let Some(summary) = payload
        .get("summary")
        .filter(|value| matches!(value, Json::Object(_)))
    else {
        return Err(Failure::code_str("schema").with_phase("usage"));
    };
    let mut clean_summary = Json::Object(Vec::new());
    for key in [
        "lifetimeTokens",
        "peakDailyTokens",
        "longestRunningTurnSec",
        "currentStreakDays",
        "longestStreakDays",
    ] {
        clean_summary.set(key, usage_wire(usage_count(summary.get(key))));
    }
    let mut buckets = Json::Null;
    let mut conflicts: BTreeSet<String> = BTreeSet::new();
    if let Some(raw) = payload.get("dailyUsageBuckets").and_then(Json::as_array) {
        let mut days: BTreeMap<String, i64> = BTreeMap::new();
        let mut conflicted: HashSet<String> = HashSet::new();
        for item in raw {
            let Some(day) = item.str_at("startDate") else {
                continue;
            };
            if !valid_iso_date(day) {
                continue;
            }
            let Some(tokens) = usage_count(item.get("tokens")) else {
                continue;
            };
            if let Some(existing) = days.get(day) {
                if *existing != tokens {
                    conflicted.insert(day.to_owned());
                }
            }
            days.insert(day.to_owned(), tokens);
        }
        for day in conflicted {
            conflicts.insert(day);
        }
        let rows = days
            .into_iter()
            .filter(|(day, _)| !conflicts.contains(day))
            .map(|(day, tokens)| {
                Json::object([
                    ("startDate", Json::from(day)),
                    ("tokens", usage_wire(Some(tokens))),
                ])
            })
            .collect();
        buckets = Json::Array(rows);
    }
    Ok(Json::object([
        ("ok", Json::Bool(true)),
        ("source", Json::from("account/usage/read")),
        ("scope", Json::from("chatgpt_account_activity")),
        ("fetched_at", Json::Int(fetched_at)),
        ("summary", clean_summary),
        ("dailyUsageBuckets", buckets),
        (
            "conflicting_dates",
            Json::Array(conflicts.into_iter().map(Json::from).collect()),
        ),
    ]))
}

fn subscription_from_credential(document: &Json, email: &str) -> Json {
    let payload = crate::vault_store::token_claims(document);
    let until = payload
        .get_path(&[
            "https://api.openai.com/auth",
            "chatgpt_subscription_active_until",
        ])
        .and_then(timestamp_value);
    let has_until = until.is_some();
    Json::object([
        ("ok", Json::Bool(true)),
        (
            "status",
            Json::from(if has_until {
                "cached_hint"
            } else {
                "not_provided"
            }),
        ),
        ("date", until.map_or(Json::Null, number_json)),
        (
            "date_kind",
            Json::from(if has_until {
                "entitlement_hint"
            } else {
                "not_available"
            }),
        ),
        (
            "source",
            Json::from(if has_until {
                "credential_claim"
            } else {
                "not_available"
            }),
        ),
        ("verified", Json::Bool(false)),
        ("observed_at", Json::Null),
        ("checked_at", Json::Null),
        ("account_read_ok", Json::Bool(false)),
        ("account_checked_online", Json::Bool(false)),
        ("error", Json::Null),
        ("billing_date_supported", Json::Bool(false)),
        ("identity_key", Json::Null),
        ("email", Json::from(email)),
    ])
}

fn candidate_failure(code: &str, retry_at: Option<f64>) -> Json {
    Json::object([
        ("ok", Json::Bool(false)),
        ("identity_verified", Json::Bool(false)),
        ("error_code", Json::from(code)),
        ("retry_at", optional_number(retry_at)),
    ])
}

fn candidate_failure_from_json(code: Json, retry_at: Option<f64>) -> Json {
    Json::object([
        ("ok", Json::Bool(false)),
        ("identity_verified", Json::Bool(false)),
        ("error_code", code),
        ("retry_at", optional_number(retry_at)),
    ])
}

fn reset_error(code: &str, message: &str) -> Json {
    reset_error_json(Json::from(code), message)
}

fn reset_error_json(code: Json, message: &str) -> Json {
    Json::object([
        ("ok", Json::Bool(false)),
        ("error_code", code),
        ("error", Json::from(message)),
    ])
}

fn reset_success(outcome: &str) -> Json {
    let message = match outcome {
        "reset" | "already_redeemed" => "额度已重置",
        "nothing_to_reset" => "当前额度无需重置",
        "no_credit" => "没有可用的重置次数",
        _ => "重置结果未确认，请点击重试",
    };
    Json::object([
        ("ok", Json::Bool(true)),
        ("outcome", Json::from(outcome)),
        ("message", Json::from(message)),
    ])
}

fn normalize_uuid(input: &str) -> Option<String> {
    let trimmed = input.trim();
    let hex: String = trimmed
        .chars()
        .filter(|ch| *ch != '-')
        .collect::<String>()
        .to_ascii_lowercase();
    if hex.len() != 32 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    if trimmed.contains('-')
        && !(trimmed.len() == 36
            && trimmed.as_bytes()[8] == b'-'
            && trimmed.as_bytes()[13] == b'-'
            && trimmed.as_bytes()[18] == b'-'
            && trimmed.as_bytes()[23] == b'-')
    {
        return None;
    }
    Some(format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    ))
}

enum PendingDecision {
    Post { request_id: String, created: bool },
    Complete(String),
    Blocked,
    RequestMismatch,
}

static RESET_RECORDS_LOCK: Mutex<()> = Mutex::new(());

fn with_reset_records_lock<T>(
    store: &Store,
    work: impl FnOnce(&Path) -> Result<T, String>,
) -> Result<T, String> {
    let _process = RESET_RECORDS_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let lock_path = store.data_dir().join(".reset-attempts.lock");
    let mut last_error = None;
    for delay_ms in [0u64, 1, 2, 5, 10, 20, 40, 80] {
        if delay_ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(delay_ms));
        }
        match atomic::exclusive_file_lock(&lock_path) {
            Ok(_lock) => {
                let records_path = store.data_dir().join("reset-attempts.json");
                return work(&records_path);
            }
            Err(error) => last_error = Some(error),
        }
    }
    let _ = last_error;
    Err("重置记录无法保存，请检查本地文件".to_owned())
}

/// Release a pending reset attempt only when this exact attempt created the
/// record and still exclusively owns it. A reused or dispatched pending
/// record is kept fail-closed.
pub fn release_owned_pending_reset(
    store: &Store,
    key: &str,
    request_id: &str,
    attempt_id: &str,
) -> bool {
    let mut removed = false;
    let result = with_reset_records_lock(store, |records_path| {
        let mut records = read_reset_records(records_path)?;
        let owned = records.get(key).is_some_and(|record| {
            record.str_at("status") == Some("pending")
                && record.str_at("request_id") == Some(request_id)
                && record.str_at("owner") == Some(attempt_id)
        });
        if owned {
            records.remove(key);
            write_reset_records(records_path, &records)?;
            removed = true;
        }
        Ok(())
    });
    result.is_ok() && removed
}

fn read_reset_records(path: &Path) -> Result<Json, String> {
    let raw = match fs::read(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Json::Object(Vec::new()))
        }
        Err(_) => return Err("重置记录无法读取，请检查本地文件".to_owned()),
    };
    if raw.len() > MAX_POLICY_BYTES {
        return Err("重置记录无法读取，请检查本地文件".to_owned());
    }
    let document =
        Json::parse_bytes(&raw).map_err(|_| "重置记录无法读取，请检查本地文件".to_owned())?;
    let Some(entries) = document.as_object() else {
        return Err("重置记录无法读取，请检查本地文件".to_owned());
    };
    if entries
        .iter()
        .any(|(_, value)| !matches!(value, Json::Object(_)))
    {
        return Err("重置记录无法读取，请检查本地文件".to_owned());
    }
    Ok(document)
}

fn write_reset_records(path: &Path, records: &Json) -> Result<(), String> {
    let bytes = records
        .to_bytes()
        .map_err(|_| "重置记录无法保存，请检查本地文件".to_owned())?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|_| "重置记录无法保存，请检查本地文件".to_owned())?;
    }
    atomic::atomic_replace(path, &bytes, true)
        .map_err(|_| "重置记录无法保存，请检查本地文件".to_owned())
}

#[cfg(windows)]
pub struct WinHttpPort;

#[cfg(windows)]
pub(crate) fn zcode_plan(provider: &str, key: &str) -> Result<HttpResponse, PortError> {
    winhttp_impl::plan(provider, key)
}
#[cfg(windows)]
pub(crate) fn dsh_wallet(token: &str) -> Result<HttpResponse, PortError> {
    winhttp_impl::wallet(token)
}

#[cfg(windows)]
pub(crate) fn release_with_progress(
    request: &HttpRequest,
    limit: usize,
    cancel: &std::sync::atomic::AtomicBool,
    progress: crate::updater::DownloadProgress<'_>,
) -> Result<HttpResponse, PortError> {
    if request.method != "GET"
        || !crate::updater::allow_url(&request.url)
        || !request.body.is_empty()
    {
        return Err(PortError::Io("invalid release request".into()));
    }
    winhttp_impl::send_release(request, limit, cancel, Some(progress))
}

#[cfg(windows)]
impl HttpPort for WinHttpPort {
    #[cfg(windows)]
    fn probe_relay(
        &self,
        origin: &str,
        identity: Option<&crate::relay_client::RelayIdentity>,
    ) -> Result<(), &'static str> {
        crate::relay_winhttp::probe(origin, identity)
    }
    fn send_bounded(
        &self,
        request: &HttpRequest,
        limit: usize,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<HttpResponse, PortError> {
        if request.method != "GET"
            || !crate::updater::allow_url(&request.url)
            || !request.body.is_empty()
        {
            return Err(PortError::Io("invalid release request".into()));
        }
        winhttp_impl::send_release(request, limit, cancel, None)
    }

    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, PortError> {
        winhttp_impl::send(request, winhttp_impl::DEFAULT_TIMEOUT_MS)
    }

    fn send_with_timeout(
        &self,
        request: &HttpRequest,
        timeout_ms: u64,
    ) -> Result<HttpResponse, PortError> {
        winhttp_impl::send(request, timeout_ms)
    }

    fn send_quota(
        &self,
        request: &HttpRequest,
        timeout_ms: u64,
        cancel: Option<&CancelFlag>,
        on_send: &mut dyn FnMut(),
    ) -> Result<HttpResponse, PortError> {
        winhttp_impl::send_quota(request, timeout_ms, cancel, on_send)
    }
}

#[cfg(windows)]
#[doc(hidden)]
pub fn winhttp_probe_request_phase_timeouts(
    timeout_ms: u64,
) -> Result<(usize, Vec<usize>, u32), PortError> {
    winhttp_impl::probe_request_phase_timeouts(timeout_ms)
}

#[cfg(all(test, windows))]
pub(crate) use winhttp_impl::{send_early_anchor_loopback, send_quota_loopback};

#[cfg(windows)]
pub(crate) use winhttp_impl::send_early_anchor;

#[cfg(windows)]
mod winhttp_impl {
    use super::{HttpRequest, HttpResponse, MAX_RESPONSE_BYTES};
    use crate::ports::PortError;
    use nx_providers::proxy::{self, CurlError, Route};
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    mod quota {
        include!("quota_net/winhttp_quota.rs");
    }
    pub(crate) use quota::send_early_anchor;
    pub(super) use quota::send_quota;
    #[cfg(test)]
    pub(crate) use quota::{send_early_anchor_loopback, send_quota_loopback};

    const WINHTTP_FLAG_SECURE: u32 = 0x0080_0000;
    const WINHTTP_OPTION_REDIRECT_POLICY: u32 = 88;
    const WINHTTP_OPTION_DISABLE_FEATURE: u32 = 63;
    const WINHTTP_DISABLE_REDIRECTS: u32 = 0x0000_0002;
    const WINHTTP_QUERY_STATUS_CODE: u32 = 19;
    const WINHTTP_QUERY_FLAG_NUMBER: u32 = 0x2000_0000;
    const WINHTTP_QUERY_RAW_HEADERS_CRLF: u32 = 22;
    const WINHTTP_OPTION_RECEIVE_TIMEOUT: u32 = 6;
    pub(super) const DEFAULT_TIMEOUT_MS: u64 = 45_000;
    const ERROR_WINHTTP_TIMEOUT: i32 = 12_002;

    #[link(name = "winhttp")]
    extern "system" {
        fn WinHttpConnect(
            session: *mut c_void,
            server: *const u16,
            port: u16,
            reserved: u32,
        ) -> *mut c_void;
        fn WinHttpOpenRequest(
            connect: *mut c_void,
            verb: *const u16,
            object: *const u16,
            version: *const u16,
            referrer: *const u16,
            accept_types: *const u16,
            flags: u32,
        ) -> *mut c_void;
        fn WinHttpSetOption(
            handle: *mut c_void,
            option: u32,
            buffer: *mut c_void,
            length: u32,
        ) -> i32;
        fn WinHttpSetTimeouts(
            handle: *mut c_void,
            resolve: i32,
            connect: i32,
            send: i32,
            receive: i32,
        ) -> i32;
        fn WinHttpSendRequest(
            request: *mut c_void,
            headers: *const u16,
            headers_length: u32,
            optional: *mut c_void,
            optional_length: u32,
            total_length: u32,
            context: usize,
        ) -> i32;
        fn WinHttpReceiveResponse(request: *mut c_void, reserved: *mut c_void) -> i32;
        fn WinHttpQueryHeaders(
            request: *mut c_void,
            info_level: u32,
            name: *const u16,
            buffer: *mut c_void,
            length: *mut u32,
            index: *mut u32,
        ) -> i32;
        fn WinHttpReadData(
            request: *mut c_void,
            buffer: *mut c_void,
            bytes_to_read: u32,
            bytes_read: *mut u32,
        ) -> i32;
        fn WinHttpQueryOption(
            handle: *mut c_void,
            option: u32,
            buffer: *mut c_void,
            length: *mut u32,
        ) -> i32;
        fn WinHttpCloseHandle(handle: *mut c_void) -> i32;
    }

    struct Handle(*mut c_void);

    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: this guard owns the WinHTTP handle and closes it once.
                unsafe {
                    if !self.0.is_null() {
                        WinHttpCloseHandle(self.0);
                    }
                }
            }
        }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn invalid_request() -> PortError {
        PortError::Invalid("fixed HTTPS origin required".to_owned())
    }

    fn remaining_timeout_ms(deadline: Instant) -> Result<i32, PortError> {
        let now = Instant::now();
        if now >= deadline {
            return Err(PortError::Timeout);
        }
        let remaining = deadline.saturating_duration_since(now).as_millis().max(1);
        Ok(remaining.min(i32::MAX as u128) as i32)
    }

    fn failure(message: &str, deadline: Instant) -> PortError {
        let last_error = std::io::Error::last_os_error().raw_os_error();
        if Instant::now() >= deadline || last_error == Some(ERROR_WINHTTP_TIMEOUT) {
            PortError::Timeout
        } else {
            PortError::Io(message.to_owned())
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn curl_request(
        route: &Route,
        request: &HttpRequest,
        limit: usize,
        budget: Duration,
        cancelled: impl Fn() -> bool,
        on_send: &mut dyn FnMut(),
    ) -> Result<HttpResponse, (PortError, bool)> {
        proxy::curl(
            route,
            &request.method,
            &request.url,
            &request.headers,
            &request.body,
            limit,
            budget,
            cancelled,
            on_send,
        )
        .map(|reply| HttpResponse {
            status: reply.status,
            headers: reply.headers,
            body: reply.body,
        })
        .map_err(|error| {
            use crate::ports::TransportError;
            let mapped = match error {
                CurlError::Connect => PortError::Transport(TransportError::Refused),
                CurlError::ProxyResponse(_) => PortError::Transport(TransportError::Protocol),
                CurlError::Certificate => PortError::Transport(TransportError::Certificate),
                CurlError::ConnectTimeout | CurlError::Timeout => PortError::Timeout,
                CurlError::Cancelled => PortError::Cancelled,
                CurlError::TooLarge => PortError::Io("response too large".into()),
                CurlError::Protocol => PortError::Transport(TransportError::Protocol),
                CurlError::Other => PortError::Io("proxy request failed".into()),
            };
            (mapped, error.can_fallback())
        })
    }

    fn tunnel_error((error, fallback): (std::io::Error, bool)) -> (PortError, bool) {
        use crate::ports::TransportError;
        let error = match error.kind() {
            std::io::ErrorKind::NotConnected => PortError::Transport(TransportError::Refused),
            std::io::ErrorKind::TimedOut => PortError::Timeout,
            std::io::ErrorKind::Interrupted => PortError::Cancelled,
            _ => PortError::Io("proxy connection failed".into()),
        };
        (error, fallback)
    }

    trait WinHttpApi {
        fn open(&self, agent: *const u16, route: &Route) -> *mut c_void;
        fn route(&self, host: &str) -> Route {
            proxy::detect("https", host, 443)
        }
        fn connection_error(&self) -> bool {
            false
        }
        fn connect(&self, session: *mut c_void, server: *const u16, port: u16) -> *mut c_void;
        fn open_request(
            &self,
            connect: *mut c_void,
            verb: *const u16,
            object: *const u16,
            flags: u32,
        ) -> *mut c_void;
        fn set_option(
            &self,
            handle: *mut c_void,
            option: u32,
            buffer: *mut c_void,
            length: u32,
        ) -> i32;
        fn set_timeouts(
            &self,
            handle: *mut c_void,
            resolve: i32,
            connect: i32,
            send: i32,
            receive: i32,
        ) -> i32;
        #[allow(clippy::too_many_arguments)]
        fn send_request(
            &self,
            request: *mut c_void,
            headers: *const u16,
            headers_length: u32,
            optional: *mut c_void,
            optional_length: u32,
            total_length: u32,
            context: usize,
        ) -> i32;
        fn receive_response(&self, request: *mut c_void, reserved: *mut c_void) -> i32;
        fn query_headers(
            &self,
            request: *mut c_void,
            info_level: u32,
            name: *const u16,
            buffer: *mut c_void,
            length: *mut u32,
            index: *mut u32,
        ) -> i32;
        fn read_data(
            &self,
            request: *mut c_void,
            buffer: *mut c_void,
            bytes_to_read: u32,
            bytes_read: *mut u32,
        ) -> i32;
    }

    struct RealWinHttp;

    impl WinHttpApi for RealWinHttp {
        fn open(&self, agent: *const u16, route: &Route) -> *mut c_void {
            unsafe { proxy::open_winhttp(agent, route, 0) }
        }

        fn connection_error(&self) -> bool {
            proxy::connect_failed(std::io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32)
        }

        fn connect(&self, session: *mut c_void, server: *const u16, port: u16) -> *mut c_void {
            // SAFETY: session is live and server is NUL-terminated.
            unsafe { WinHttpConnect(session, server, port, 0) }
        }

        fn open_request(
            &self,
            connect: *mut c_void,
            verb: *const u16,
            object: *const u16,
            flags: u32,
        ) -> *mut c_void {
            // SAFETY: connect handle is live and verb/object are NUL-terminated.
            unsafe { WinHttpOpenRequest(connect, verb, object, null(), null(), null(), flags) }
        }

        fn set_option(
            &self,
            handle: *mut c_void,
            option: u32,
            buffer: *mut c_void,
            length: u32,
        ) -> i32 {
            // SAFETY: handle is live and buffer is valid for length bytes.
            unsafe { WinHttpSetOption(handle, option, buffer, length) }
        }

        fn set_timeouts(
            &self,
            handle: *mut c_void,
            resolve: i32,
            connect: i32,
            send: i32,
            receive: i32,
        ) -> i32 {
            // SAFETY: handle is live and timeout values are plain integers.
            unsafe { WinHttpSetTimeouts(handle, resolve, connect, send, receive) }
        }

        fn send_request(
            &self,
            request: *mut c_void,
            headers: *const u16,
            headers_length: u32,
            optional: *mut c_void,
            optional_length: u32,
            total_length: u32,
            context: usize,
        ) -> i32 {
            // SAFETY: all handles and buffers are live for the call.
            unsafe {
                WinHttpSendRequest(
                    request,
                    headers,
                    headers_length,
                    optional,
                    optional_length,
                    total_length,
                    context,
                )
            }
        }

        fn receive_response(&self, request: *mut c_void, reserved: *mut c_void) -> i32 {
            // SAFETY: request handle is live and reserved is caller-provided.
            unsafe { WinHttpReceiveResponse(request, reserved) }
        }

        fn query_headers(
            &self,
            request: *mut c_void,
            info_level: u32,
            name: *const u16,
            buffer: *mut c_void,
            length: *mut u32,
            index: *mut u32,
        ) -> i32 {
            // SAFETY: request handle is live and buffer/length are valid for the query.
            unsafe { WinHttpQueryHeaders(request, info_level, name, buffer, length, index) }
        }

        fn read_data(
            &self,
            request: *mut c_void,
            buffer: *mut c_void,
            bytes_to_read: u32,
            bytes_read: *mut u32,
        ) -> i32 {
            // SAFETY: request handle is live and buffer is writable for bytes_to_read.
            unsafe { WinHttpReadData(request, buffer, bytes_to_read, bytes_read) }
        }
    }

    fn apply_remaining_timeouts<A: WinHttpApi + ?Sized>(
        api: &A,
        handle: *mut c_void,
        deadline: Instant,
    ) -> Result<(), PortError> {
        let remaining = remaining_timeout_ms(deadline)?;
        let ok = api.set_timeouts(handle, remaining, remaining, remaining, remaining);
        if ok == 0 {
            return Err(failure("winhttp timeout setup failed", deadline));
        }
        Ok(())
    }

    fn query_u32_option(handle: *mut c_void, option: u32) -> Result<u32, PortError> {
        let mut value = 0u32;
        let mut length = u32::try_from(std::mem::size_of::<u32>()).unwrap_or(u32::MAX);
        // SAFETY: handle is live and value/length are valid storage for a u32.
        let ok = unsafe {
            WinHttpQueryOption(handle, option, (&mut value as *mut u32).cast(), &mut length)
        };
        if ok == 0 {
            return Err(PortError::Io("winhttp query option failed".to_owned()));
        }
        Ok(value)
    }

    struct ProbeWinHttp {
        real: RealWinHttp,
        request_handle: std::sync::Mutex<Option<usize>>,
        phase_targets: std::sync::Mutex<Vec<usize>>,
        receive_timeout: std::sync::Mutex<u32>,
        body_sent: std::sync::Mutex<bool>,
    }

    impl ProbeWinHttp {
        fn new() -> Self {
            Self {
                real: RealWinHttp,
                request_handle: std::sync::Mutex::new(None),
                phase_targets: std::sync::Mutex::new(Vec::new()),
                receive_timeout: std::sync::Mutex::new(45_000),
                body_sent: std::sync::Mutex::new(false),
            }
        }
    }

    impl WinHttpApi for ProbeWinHttp {
        fn open(&self, agent: *const u16, route: &Route) -> *mut c_void {
            self.real.open(agent, route)
        }

        fn route(&self, _: &str) -> Route {
            Route::bypass()
        }

        fn connect(&self, session: *mut c_void, server: *const u16, port: u16) -> *mut c_void {
            self.real.connect(session, server, port)
        }

        fn open_request(
            &self,
            connect: *mut c_void,
            verb: *const u16,
            object: *const u16,
            flags: u32,
        ) -> *mut c_void {
            let handle = self.real.open_request(connect, verb, object, flags);
            if !handle.is_null() {
                *self.request_handle.lock().unwrap() = Some(handle as usize);
            }
            handle
        }

        fn set_option(
            &self,
            handle: *mut c_void,
            option: u32,
            buffer: *mut c_void,
            length: u32,
        ) -> i32 {
            self.real.set_option(handle, option, buffer, length)
        }

        fn set_timeouts(
            &self,
            handle: *mut c_void,
            resolve: i32,
            connect: i32,
            send: i32,
            receive: i32,
        ) -> i32 {
            let result = self
                .real
                .set_timeouts(handle, resolve, connect, send, receive);
            if self.request_handle.lock().unwrap().is_some() {
                self.phase_targets.lock().unwrap().push(handle as usize);
                if let Ok(value) = query_u32_option(handle, WINHTTP_OPTION_RECEIVE_TIMEOUT) {
                    *self.receive_timeout.lock().unwrap() = value;
                }
            }
            result
        }

        fn send_request(
            &self,
            _request: *mut c_void,
            _headers: *const u16,
            _headers_length: u32,
            _optional: *mut c_void,
            _optional_length: u32,
            _total_length: u32,
            _context: usize,
        ) -> i32 {
            1
        }

        fn receive_response(&self, _request: *mut c_void, _reserved: *mut c_void) -> i32 {
            1
        }

        fn query_headers(
            &self,
            _request: *mut c_void,
            info_level: u32,
            _name: *const u16,
            buffer: *mut c_void,
            length: *mut u32,
            _index: *mut u32,
        ) -> i32 {
            if length.is_null() {
                return 0;
            }
            if info_level == WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER {
                if buffer.is_null() {
                    return 0;
                }
                // SAFETY: buffer is caller-provided storage for the status u32.
                unsafe {
                    *buffer.cast::<u32>() = 200;
                    *length = 4;
                }
                return 1;
            }
            if info_level == WINHTTP_QUERY_RAW_HEADERS_CRLF {
                let text: Vec<u16> = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n"
                    .encode_utf16()
                    .collect();
                let needed = u32::try_from(text.len() * 2).unwrap_or(u32::MAX);
                if buffer.is_null() {
                    // SAFETY: length is non-null (checked above).
                    unsafe {
                        *length = needed;
                    }
                    return 1;
                }
                // SAFETY: length is non-null and buffer is writable for *length bytes.
                let capacity = unsafe { *length as usize / 2 };
                if capacity < text.len() {
                    // SAFETY: length is non-null.
                    unsafe {
                        *length = needed;
                    }
                    return 0;
                }
                // SAFETY: buffer has capacity for text.len() u16 values.
                unsafe {
                    std::ptr::copy_nonoverlapping(text.as_ptr(), buffer.cast::<u16>(), text.len());
                    *length = needed;
                }
                return 1;
            }
            0
        }

        fn read_data(
            &self,
            _request: *mut c_void,
            buffer: *mut c_void,
            bytes_to_read: u32,
            bytes_read: *mut u32,
        ) -> i32 {
            if bytes_read.is_null() {
                return 0;
            }
            let mut sent = self.body_sent.lock().unwrap();
            if *sent {
                // SAFETY: bytes_read is non-null.
                unsafe {
                    *bytes_read = 0;
                }
                return 1;
            }
            if buffer.is_null() {
                return 0;
            }
            let body = b"ok";
            let take = body.len().min(bytes_to_read as usize);
            // SAFETY: buffer is writable for bytes_to_read bytes and bytes_read is non-null.
            unsafe {
                std::ptr::copy_nonoverlapping(body.as_ptr(), buffer.cast::<u8>(), take);
                *bytes_read = u32::try_from(take).unwrap_or(0);
            }
            *sent = true;
            1
        }
    }

    pub fn probe_request_phase_timeouts(
        timeout_ms: u64,
    ) -> Result<(usize, Vec<usize>, u32), PortError> {
        let request = HttpRequest {
            method: "GET".to_owned(),
            url: "https://chatgpt.com/backend-api/wham/usage".to_owned(),
            headers: Vec::new(),
            body: Vec::new(),
        };
        let probe = ProbeWinHttp::new();
        let response = send_with(&request, timeout_ms, &probe, None)?;
        if response.status != 200 {
            return Err(PortError::Io("winhttp probe failed".to_owned()));
        }
        let request_handle = probe
            .request_handle
            .lock()
            .unwrap()
            .ok_or_else(|| PortError::Io("winhttp probe missing request".to_owned()))?;
        let targets = probe.phase_targets.lock().unwrap().clone();
        let receive = *probe.receive_timeout.lock().unwrap();
        Ok((request_handle, targets, receive))
    }

    pub fn send(request: &HttpRequest, timeout_ms: u64) -> Result<HttpResponse, PortError> {
        send_with(request, timeout_ms, &RealWinHttp, None)
    }

    pub fn send_release(
        request: &HttpRequest,
        limit: usize,
        cancel: &AtomicBool,
        progress: Option<crate::updater::DownloadProgress<'_>>,
    ) -> Result<HttpResponse, PortError> {
        send_with(
            request,
            180_000,
            &RealWinHttp,
            Some((limit, cancel, progress)),
        )
    }

    pub(super) fn plan(provider: &str, key: &str) -> Result<HttpResponse, PortError> {
        let host = match provider {
            "zai" => "api.z.ai",
            "bigmodel" => "open.bigmodel.cn",
            _ => return Err(invalid_request()),
        };
        if key.is_empty() || key.len() > 8192 || !key.bytes().all(|v| v.is_ascii_graphic()) {
            return Err(invalid_request());
        }
        let req = HttpRequest {
            method: "GET".into(),
            url: format!("https://{host}/api/monitor/usage/quota/limit"),
            headers: vec![("Authorization".into(), key.into())],
            body: vec![],
        };
        send_to(&req, 8000, &RealWinHttp, None, true)
    }
    pub(super) fn wallet(token: &str) -> Result<HttpResponse, PortError> {
        let request = HttpRequest {
            method: "GET".into(),
            url: "https://platform.deepseek.com/api/v0/users/get_user_summary".into(),
            headers: vec![("x-dsh-auth-token".into(), token.into())],
            body: vec![],
        };
        send_to(&request, 8000, &RealWinHttp, None, true)
    }
    fn send_with<A: WinHttpApi + ?Sized>(
        request: &HttpRequest,
        timeout_ms: u64,
        api: &A,
        release: Option<(
            usize,
            &AtomicBool,
            Option<crate::updater::DownloadProgress<'_>>,
        )>,
    ) -> Result<HttpResponse, PortError> {
        send_to(request, timeout_ms, api, release, false)
    }
    fn request_headers(request: &HttpRequest) -> Result<Vec<u16>, PortError> {
        let mut header_text = String::new();
        for (name, value) in &request.headers {
            if name.eq_ignore_ascii_case("user-agent") {
                continue;
            }
            if name.contains(['\r', '\n', ':']) || value.contains(['\r', '\n']) {
                return Err(invalid_request());
            }
            header_text.push_str(name);
            header_text.push_str(": ");
            header_text.push_str(value);
            header_text.push_str("\r\n");
        }
        Ok(if header_text.is_empty() {
            Vec::new()
        } else {
            wide(&header_text)
        })
    }

    fn response_headers<A: WinHttpApi + ?Sized>(
        api: &A,
        handle: *mut c_void,
    ) -> Result<(u32, Vec<(String, String)>), PortError> {
        let mut status = 0u32;
        let mut status_length = 4u32;
        let status_ok = api.query_headers(
            handle,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&mut status as *mut u32).cast(),
            &mut status_length,
            null_mut(),
        );
        if status_ok == 0 {
            return Err(PortError::Io("winhttp status failed".to_owned()));
        }
        let mut header_bytes = 0u32;
        api.query_headers(
            handle,
            WINHTTP_QUERY_RAW_HEADERS_CRLF,
            null(),
            null_mut(),
            &mut header_bytes,
            null_mut(),
        );
        let mut headers = Vec::new();
        if header_bytes > 0 {
            let mut buffer = vec![0u16; (header_bytes as usize).div_ceil(2) + 1];
            let mut length = u32::try_from(buffer.len() * 2).unwrap_or(u32::MAX);
            let ok = api.query_headers(
                handle,
                WINHTTP_QUERY_RAW_HEADERS_CRLF,
                null(),
                buffer.as_mut_ptr().cast(),
                &mut length,
                null_mut(),
            );
            if ok != 0 {
                let decoded = String::from_utf16_lossy(&buffer);
                for line in decoded.split("\r\n") {
                    let line = line.trim();
                    if line.is_empty() {
                        continue;
                    }
                    if let Some((name, value)) = line.split_once(':') {
                        headers.push((name.trim().to_owned(), value.trim().to_owned()));
                    }
                }
            }
        }
        Ok((status, headers))
    }

    fn send_to<A: WinHttpApi + ?Sized>(
        request: &HttpRequest,
        timeout_ms: u64,
        api: &A,
        release: Option<(
            usize,
            &AtomicBool,
            Option<crate::updater::DownloadProgress<'_>>,
        )>,
        wallet: bool,
    ) -> Result<HttpResponse, PortError> {
        if !matches!(request.method.as_str(), "GET" | "POST") {
            return Err(invalid_request());
        }
        if request
            .url
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || ch == '\\' || ch == '#')
        {
            return Err(invalid_request());
        }
        let (host, rest) = if wallet {
            match request.url.as_str() {
                "https://platform.deepseek.com/api/v0/users/get_user_summary" => {
                    ("platform.deepseek.com", "/api/v0/users/get_user_summary")
                }
                "https://api.z.ai/api/monitor/usage/quota/limit" => {
                    ("api.z.ai", "/api/monitor/usage/quota/limit")
                }
                "https://open.bigmodel.cn/api/monitor/usage/quota/limit" => {
                    ("open.bigmodel.cn", "/api/monitor/usage/quota/limit")
                }
                _ => return Err(invalid_request()),
            }
        } else if release.is_some() {
            let rest = request
                .url
                .strip_prefix("https://")
                .ok_or_else(invalid_request)?;
            let slash = rest.find('/').ok_or_else(invalid_request)?;
            (&rest[..slash], &rest[slash..])
        } else if request.method == "POST" && request.url == super::OAUTH_REFRESH_URL {
            ("auth.openai.com", "/oauth/token")
        } else {
            let rest = request
                .url
                .strip_prefix("https://chatgpt.com")
                .ok_or_else(invalid_request)?;
            if !rest.starts_with("/backend-api/") {
                return Err(invalid_request());
            }
            ("chatgpt.com", rest)
        };
        if timeout_ms == 0 {
            return Err(PortError::Timeout);
        }
        let route = api.route(host);
        proxy::send(route, Duration::from_millis(timeout_ms), |route, budget| {
            if route.curl_proxy().is_some() {
                let limit = if wallet {
                    65536
                } else {
                    release.map_or(MAX_RESPONSE_BYTES, |(limit, _, _)| limit)
                };
                let response = curl_request(
                    route,
                    request,
                    limit,
                    budget,
                    || release.is_some_and(|(_, cancel, _)| cancel.load(Ordering::Acquire)),
                    &mut || {},
                )?;
                if let Some(progress) = release
                    .and_then(|(_, _, progress)| progress)
                    .filter(|_| response.status == 200)
                {
                    progress(response.body.len(), Some(response.body.len()));
                }
                return Ok(response);
            }
            let started = Instant::now();
            let tunnel =
                proxy::ConnectTunnel::prepare_cancellable(route, host, 443, budget, || {
                    release.is_some_and(|(_, cancel, _)| cancel.load(Ordering::Acquire))
                })
                .map_err(tunnel_error)?;
            let effective = tunnel.as_ref().map_or(route, proxy::ConnectTunnel::route);
            let mut connect_failed = false;
            send_native(
                request,
                host,
                rest,
                started + budget,
                api,
                effective,
                release,
                wallet,
                &mut connect_failed,
            )
            .map_err(|error| (error, route.mode == proxy::Mode::Auto && connect_failed))
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn send_native<A: WinHttpApi + ?Sized>(
        request: &HttpRequest,
        host: &str,
        rest: &str,
        deadline: Instant,
        api: &A,
        route: &Route,
        release: Option<(
            usize,
            &AtomicBool,
            Option<crate::updater::DownloadProgress<'_>>,
        )>,
        wallet: bool,
        connect_failed: &mut bool,
    ) -> Result<HttpResponse, PortError> {
        let agent = wide(&format!("ChatGPTnx/{}", crate::assets::PRODUCT_VERSION));
        let session_raw = api.open(agent.as_ptr(), route);
        if session_raw.is_null() {
            return Err(PortError::Io("winhttp open failed".to_owned()));
        }
        let session = Handle(session_raw);
        apply_remaining_timeouts(api, session.0, deadline)?;
        let server = wide(host);
        apply_remaining_timeouts(api, session.0, deadline)?;
        let connect_raw = api.connect(session.0, server.as_ptr(), 443);
        if connect_raw.is_null() {
            return Err(failure("winhttp connect failed", deadline));
        }
        let connect = Handle(connect_raw);
        let verb = wide(&request.method);
        let object = wide(rest);
        let request_raw = api.open_request(
            connect.0,
            verb.as_ptr(),
            object.as_ptr(),
            WINHTTP_FLAG_SECURE,
        );
        if request_raw.is_null() {
            return Err(failure("winhttp request failed", deadline));
        }
        let request_handle = Handle(request_raw);
        let redirect_policy: u32 = 0;
        let policy_ok = api.set_option(
            request_handle.0,
            WINHTTP_OPTION_REDIRECT_POLICY,
            (&redirect_policy as *const u32).cast_mut().cast(),
            4,
        );
        if policy_ok == 0 {
            return Err(failure("winhttp redirect policy failed", deadline));
        }
        let disabled: u32 = WINHTTP_DISABLE_REDIRECTS;
        let disable_ok = api.set_option(
            request_handle.0,
            WINHTTP_OPTION_DISABLE_FEATURE,
            (&disabled as *const u32).cast_mut().cast(),
            4,
        );
        if disable_ok == 0 {
            return Err(failure("winhttp disable redirects failed", deadline));
        }
        let headers_wide = request_headers(request)?;
        let headers_ptr = if headers_wide.is_empty() {
            null()
        } else {
            headers_wide.as_ptr()
        };
        let headers_length = if headers_wide.is_empty() { 0 } else { u32::MAX };
        let mut body = request.body.clone();
        let body_length = u32::try_from(body.len())
            .map_err(|_| PortError::Invalid("request body too large".to_owned()))?;
        let body_ptr = if body.is_empty() {
            null_mut()
        } else {
            body.as_mut_ptr().cast()
        };
        apply_remaining_timeouts(api, request_handle.0, deadline)?;
        let sent = api.send_request(
            request_handle.0,
            headers_ptr,
            headers_length,
            body_ptr,
            body_length,
            body_length,
            0,
        );
        if sent == 0 {
            *connect_failed = api.connection_error();
            return Err(failure("winhttp send failed", deadline));
        }
        apply_remaining_timeouts(api, request_handle.0, deadline)?;
        let received = api.receive_response(request_handle.0, null_mut());
        if received == 0 {
            return Err(failure("winhttp receive failed", deadline));
        }
        let (status, headers) = response_headers(api, request_handle.0)?;
        let mut response_body = Vec::new();
        let mut chunk = [0u8; 16 * 1024];
        let limit = if wallet {
            65536
        } else {
            release.map_or(MAX_RESPONSE_BYTES, |(limit, _, _)| limit)
        };
        let progress = release.and_then(|(_, _, progress)| progress);
        let total = headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
            .and_then(|(_, value)| value.parse::<usize>().ok())
            .filter(|size| *size > 0 && *size <= limit);
        if let Some(progress) = progress.filter(|_| status == 200) {
            progress(0, total);
        }
        while release.is_none() || status == 200 {
            if release.is_some_and(|(_, cancel, _)| cancel.load(Ordering::Acquire)) {
                return Err(PortError::Io("release request cancelled".into()));
            }
            let mut read = 0u32;
            apply_remaining_timeouts(api, request_handle.0, deadline)?;
            let ok = api.read_data(
                request_handle.0,
                chunk.as_mut_ptr().cast(),
                u32::try_from(chunk.len()).unwrap_or(u32::MAX),
                &mut read,
            );
            if ok == 0 {
                return Err(failure("winhttp read failed", deadline));
            }
            if read == 0 {
                break;
            }
            response_body.extend_from_slice(&chunk[..read as usize]);
            if let Some(progress) = progress {
                progress(response_body.len(), total);
            }
            if response_body.len() > limit {
                response_body.truncate(limit + 1);
                break;
            }
        }
        Ok(HttpResponse {
            status: u16::try_from(status).unwrap_or(599),
            headers,
            body: response_body,
        })
    }
}

#[test]
fn single_window_allows_null_but_rejects_broken_secondary() {
    for (secondary, valid) in [("null", true), ("{}", false), ("42", false)] {
        let body=r#"{"rate_limit":{"primary_window":{"used_percent":25,"limit_window_seconds":18000,"reset_at":1900000000},"secondary_window":SECONDARY},"plan_type":"plus"}"#.replace("SECONDARY",secondary);
        let raw = Json::parse_bytes(body.as_bytes()).unwrap();
        assert_eq!(
            limits_payload(&raw)
                .and_then(|v| normalize_limits(&v, "a@example.com", 1800000000))
                .is_ok(),
            valid
        );
    }
}

#[cfg(all(test, windows))]
mod preflight_tests {
    use super::*;
    use crate::ports::{FakeClock, FakeHttp};

    #[test]
    fn hot_candidate_obeys_latest_429_and_network_backoff() {
        let root = std::env::temp_dir().join(format!("nx-hot-policy-{}", nx_vault::random_hex(8)));
        let store = Store::new(root.join("store"), root.join("codex")).unwrap();
        store.ensure_layout().unwrap();
        let email = "fixture@example.invalid";
        let claims = format!(r#"{{"email":"{email}"}}"#);
        let claims = nx_vault::base64::encode_url_nopad(claims.as_bytes());
        let raw = format!(
            r#"{{"tokens":{{"account_id":"fixture","access_token":"fixture","id_token":"e30.{claims}.fixture"}}}}"#
        );
        store.write_snapshot(email, raw.as_bytes()).unwrap();
        let path = store.snapshot_path(email).unwrap();
        let state = QuotaState::new(store.clone());
        let clock = FakeClock::new(1_700_000_000);
        let http = FakeHttp::new();
        let net = QuotaNet::new(&http, &clock, &state);
        assert!(net.candidate_policy_allows(email, &path));

        let mut data = PolicyData::default();
        let credential = credential_fingerprint(raw.as_bytes()).unwrap();
        data.accounts.insert(
            account_key(email, "account"),
            PolicyEntry {
                credential,
                error_code: Some(429.into()),
                retry_at: clock.now_unix() as f64 + 30.0,
                updated_at: clock.now_unix() as f64,
                ..PolicyEntry::default()
            },
        );
        write_policy(&store, &data).unwrap();
        assert!(!net.candidate_policy_allows(email, &path));
        clock.advance(30);
        assert!(net.candidate_policy_allows(email, &path));

        data.network
            .recent
            .insert(account_key(email, "account"), clock.now_unix() as f64);
        data.network.retry_at = clock.now_unix() as f64 + 30.0;
        write_policy(&store, &data).unwrap();
        assert!(!net.candidate_policy_allows(email, &path));
        assert!(http.requests().is_empty());
        fs::remove_dir_all(root).unwrap();
    }
}
