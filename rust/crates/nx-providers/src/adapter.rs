use crate::credentials::{valid_token, Stored, VaultSession};
use crate::{http, official, Account, BalanceSnapshot};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, LazyLock, Mutex, Weak};
use std::time::SystemTime;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Fresh,
    Disconnected,
    Reauthorize,
    RateLimited { retry_at: SystemTime },
    Forbidden,
    Network,
    RedirectBlocked,
    HttpError(u32),
    InvalidResponse,
    IdentityMismatch,
    UnsupportedAccount,
    UnsupportedPlatform,
    InvalidCredential,
    BindingChanged,
    Vault,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refresh {
    pub status: Status,
    pub snapshot: Option<Arc<BalanceSnapshot>>,
}

/// Opaque handle for one grant generation. A replaced handle cannot refresh or revoke its successor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connection {
    account: Account,
    generation: String,
}

impl Connection {
    pub fn account(&self) -> &Account {
        &self.account
    }
}

pub trait Adapter {
    /// Store the user-supplied grant. The first snapshot read checks authorization.
    /// Copilot personal billing requires a fine-grained PAT with Plan read permission.
    fn bind(&self, account: Account, bearer: &str) -> Result<Connection, Status>;
    fn read_snapshot(&self, connection: &Connection) -> Refresh;
    /// Locally revoke this grant. Issuer-side revocation is managed by the provider.
    fn disconnect(&self, connection: &Connection) -> Result<(), Status>;
}

type Accounts = Mutex<HashMap<Account, Arc<Mutex<AccountState>>>>;
type ProcessVaults = Mutex<HashMap<PathBuf, Weak<Accounts>>>;

static PROCESS_VAULTS: LazyLock<ProcessVaults> = LazyLock::new(Mutex::default);

#[derive(Clone)]
pub struct ProviderClient {
    root: PathBuf,
    accounts: Arc<Accounts>,
    #[cfg(all(any(test, feature = "test-loopback"), windows))]
    loopback_port: Option<u16>,
}

impl ProviderClient {
    /// Use a dedicated data root. The provider credential directories are current-user private.
    /// Refresh state is shared in this process and held in memory.
    pub fn new(root: &Path) -> Result<Self, Status> {
        let root = nx_vault::atomic::assert_safe_path(root).map_err(|_| Status::Vault)?;
        let mut process = PROCESS_VAULTS.lock().unwrap();
        process.retain(|_, accounts| accounts.strong_count() > 0);
        let accounts = process
            .get(&root)
            .and_then(Weak::upgrade)
            .unwrap_or_else(|| {
                let accounts = Arc::new(Accounts::default());
                process.insert(root.clone(), Arc::downgrade(&accounts));
                accounts
            });
        Ok(Self {
            root,
            accounts,
            #[cfg(all(any(test, feature = "test-loopback"), windows))]
            loopback_port: None,
        })
    }

    /// Recover a bound connection or its reauthorization state after a restart.
    pub fn resume(&self, account: Account) -> Result<Option<Connection>, Status> {
        official::request(&account, SystemTime::now())?;
        let store = VaultSession::lock(&self.root, &account)?;
        Ok(store
            .read()?
            .resumable_generation()
            .map(|generation| Connection {
                account,
                generation: generation.to_owned(),
            }))
    }

    fn state(&self, account: &Account) -> Arc<Mutex<AccountState>> {
        self.accounts
            .lock()
            .unwrap()
            .entry(account.clone())
            .or_default()
            .clone()
    }

    fn fetch(&self, account: &Account, token: &str) -> Result<BalanceSnapshot, Status> {
        let request = official::request(account, SystemTime::now())?;
        #[cfg(all(any(test, feature = "test-loopback"), windows))]
        let response = match self.loopback_port {
            Some(port) => http::get_loopback(&request.route, token, port),
            None => http::get(&request.route, token),
        }?;
        #[cfg(not(all(any(test, feature = "test-loopback"), windows)))]
        let response = http::get(&request.route, token)?;

        let now = SystemTime::now();
        match response.status {
            200 => official::decode(account, request, &response.body, now),
            300..=399 => Err(Status::RedirectBlocked),
            401 => Err(Status::Reauthorize),
            403 | 429 => Err(response
                .rate_limit_retry_at(now)
                .map_or(Status::Forbidden, |retry_at| Status::RateLimited {
                    retry_at,
                })),
            status => Err(Status::HttpError(status)),
        }
    }

    fn active_token(&self, connection: &Connection) -> Result<String, Status> {
        let store = VaultSession::lock(&self.root, &connection.account)?;
        match store.read()? {
            Stored::Bound { generation, token } if generation == connection.generation => Ok(token),
            Stored::Revoked { generation, reason } if generation == connection.generation => {
                Err(reason)
            }
            Stored::Missing => Err(Status::Disconnected),
            _ => Err(Status::BindingChanged),
        }
    }

    fn commit_refresh(
        &self,
        connection: &Connection,
        state: &mut AccountState,
        result: Result<BalanceSnapshot, Status>,
    ) -> Refresh {
        let store = match VaultSession::lock(&self.root, &connection.account) {
            Ok(store) => store,
            Err(status) => return state.failed(status),
        };
        match store.read() {
            Ok(Stored::Bound { generation, .. }) if generation == connection.generation => {}
            Ok(Stored::Revoked { generation, reason }) if generation == connection.generation => {
                return state.failed(reason);
            }
            Err(status) => return state.failed(status),
            _ => {
                return Refresh {
                    status: Status::BindingChanged,
                    snapshot: None,
                }
            }
        }
        match result {
            Ok(snapshot) => {
                state.snapshot = Some(Arc::new(snapshot));
                state.retry_at = None;
                Refresh {
                    status: Status::Fresh,
                    snapshot: state.snapshot.clone(),
                }
            }
            Err(status) => {
                if status == Status::Reauthorize {
                    state.rejected = true;
                    // Keep the local reauthorization requirement even if the vault write fails.
                    if let Err(error) = store.revoke(&connection.generation, status) {
                        return state.failed(error);
                    }
                }
                if let Status::RateLimited { retry_at } = status {
                    state.retry_at = Some(retry_at);
                }
                state.failed(status)
            }
        }
    }

    /// Test-only transport. The endpoint is fixed to IPv4 loopback.
    #[doc(hidden)]
    #[cfg(all(any(test, feature = "test-loopback"), windows))]
    pub fn loopback(root: &Path, port: u16) -> Self {
        Self {
            loopback_port: Some(port),
            ..Self::new(root).unwrap()
        }
    }
}

impl Adapter for ProviderClient {
    fn bind(&self, account: Account, bearer: &str) -> Result<Connection, Status> {
        official::request(&account, SystemTime::now())?;
        if !valid_token(bearer) {
            return Err(Status::InvalidCredential);
        }
        let entry = self.state(&account);
        let mut state = entry.lock().unwrap();
        let store = VaultSession::lock(&self.root, &account)?;
        let generation = nx_vault::random_hex(16);
        store.bind(&generation, bearer)?;
        state.reset_generation(&generation);
        Ok(Connection {
            account,
            generation,
        })
    }

    fn read_snapshot(&self, connection: &Connection) -> Refresh {
        let entry = self.state(&connection.account);
        let mut state = entry.lock().unwrap();
        let token = match self.active_token(connection) {
            Ok(token) => token,
            Err(status @ (Status::BindingChanged | Status::Disconnected)) => {
                return Refresh {
                    status,
                    snapshot: None,
                }
            }
            Err(status) if state.matches(connection) => return state.failed(status),
            Err(status) => {
                return Refresh {
                    status,
                    snapshot: None,
                }
            }
        };
        state.reset_generation(&connection.generation);
        if state.rejected {
            return state.failed(Status::Reauthorize);
        }
        if let Some(retry_at) = state.retry_at.filter(|until| *until > SystemTime::now()) {
            return state.failed(Status::RateLimited { retry_at });
        }
        if let Some(flight) = state.flight.clone() {
            drop(state);
            return flight.wait();
        }
        let flight = Arc::new(Flight::default());
        state.flight = Some(flight.clone());
        drop(state);

        let result = self.fetch(&connection.account, &token);
        let mut state = entry.lock().unwrap();
        let outcome = if state.matches(connection) {
            state.flight = None;
            self.commit_refresh(connection, &mut state, result)
        } else {
            Refresh {
                status: Status::BindingChanged,
                snapshot: None,
            }
        };
        flight.complete(outcome.clone());
        outcome
    }

    fn disconnect(&self, connection: &Connection) -> Result<(), Status> {
        let entry = self.state(&connection.account);
        let mut state = entry.lock().unwrap();
        let store = VaultSession::lock(&self.root, &connection.account)?;
        match store.read()? {
            Stored::Bound { generation, .. } if generation == connection.generation => {
                store.revoke(&generation, Status::Disconnected)?;
            }
            Stored::Revoked { generation, .. } if generation == connection.generation => {
                store.revoke(&generation, Status::Disconnected)?;
            }
            _ => return Err(Status::BindingChanged),
        }
        *state = AccountState::default();
        Ok(())
    }
}

#[derive(Default)]
struct AccountState {
    generation: Option<String>,
    snapshot: Option<Arc<BalanceSnapshot>>,
    flight: Option<Arc<Flight>>,
    retry_at: Option<SystemTime>,
    rejected: bool,
}

impl AccountState {
    fn matches(&self, connection: &Connection) -> bool {
        self.generation.as_deref() == Some(&connection.generation)
    }

    fn reset_generation(&mut self, generation: &str) {
        if self.generation.as_deref() != Some(generation) {
            *self = Self {
                generation: Some(generation.to_owned()),
                ..Self::default()
            };
        }
    }

    fn failed(&mut self, status: Status) -> Refresh {
        if let Some(snapshot) = &mut self.snapshot {
            Arc::make_mut(snapshot).stale = true;
        }
        Refresh {
            status,
            snapshot: self.snapshot.clone(),
        }
    }
}

#[derive(Default)]
struct Flight {
    result: Mutex<Option<Refresh>>,
    ready: Condvar,
}

impl Flight {
    fn wait(&self) -> Refresh {
        let result = self
            .ready
            .wait_while(self.result.lock().unwrap(), |value| value.is_none())
            .unwrap();
        result.as_ref().unwrap().clone()
    }

    fn complete(&self, refresh: Refresh) {
        *self.result.lock().unwrap() = Some(refresh);
        self.ready.notify_all();
    }
}

#[cfg(all(test, windows))]
#[path = "loopback_tests.rs"]
mod loopback_tests;
