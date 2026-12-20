//! `#133` `_held_notice()` rule: allow a single unedited, unattended,
//! pre-commit `trusted-local:orchestration:session:<sid>` mail card queued
//! behind a usage limit (preventing the 15:31 mutual deadlock). Mixed queues,
//! human cards, unknown sources and manual pauses still block dispatch.
use nx_vault::json::Json;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HeldNoticeColumns {
    pub queue_cards_revision: bool,
    pub queue_cards_message_id: bool,
    pub queue_cards_payload_json: bool,
    pub receipts_method: bool,
    pub receipts_accepted_at: bool,
    pub items_sequence: bool,
}

impl HeldNoticeColumns {
    pub fn all_present(self) -> bool {
        self.queue_cards_revision
            && self.queue_cards_message_id
            && self.queue_cards_payload_json
            && self.receipts_method
            && self.receipts_accepted_at
            && self.items_sequence
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandReceipt {
    pub accepted_at: Option<i64>,
    pub caller_key: String,
    pub method: String,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueCard {
    pub session_id: String,
    pub epoch: String,
    pub message_id: String,
    pub state: String,
    pub revision: Option<i64>,
    pub payload_json: Option<String>,
    /// Matching `agent_session_command_receipts` row for the message, if any.
    pub receipt: Option<CommandReceipt>,
}

impl QueueCard {
    /// Evaluate the exact payload predicates used by the SQL query.
    /// Returns `(queuedAt.sequence, clean)`.
    pub fn payload_state(&self) -> (Option<i64>, bool) {
        let Some(raw) = self.payload_json.as_deref() else {
            return (None, false);
        };
        let Ok(payload) = Json::parse(raw) else {
            return (None, false);
        };
        if !matches!(payload, Json::Object(_)) {
            return (None, false);
        }
        let Some(queued_at) = payload
            .get("queuedAt")
            .filter(|value| matches!(value, Json::Object(_)))
        else {
            return (None, false);
        };
        let sequence = queued_at.int_at("sequence");
        let epoch_matches = queued_at.str_at("epoch") == Some(self.epoch.as_str());
        let is_null = |key: &str| {
            payload
                .get(key)
                .is_some_and(|value| matches!(value, Json::Null))
        };
        let clean = epoch_matches
            && payload.bool_at("unattended") == Some(true)
            && payload.str_at("deliveryMode") == Some("queue")
            && payload.str_at("optionsAgent") == Some("codex")
            && is_null("holdReason")
            && is_null("returnedReason")
            && is_null("returnedRejection")
            && is_null("consumedAs");
        (sequence, clean)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldNotice {
    pub session: String,
    pub epoch: String,
    pub fence: i64,
    pub key: String,
    pub sequence: i64,
    pub accepted: i64,
}

impl HeldNotice {
    pub fn to_json(&self) -> Json {
        Json::Array(vec![
            Json::from(&self.session),
            Json::from(&self.epoch),
            Json::Int(self.fence),
            Json::from(&self.key),
            Json::Int(self.sequence),
            Json::Int(self.accepted),
        ])
    }
}

pub struct HeldNoticeInput<'a> {
    pub session: &'a str,
    pub epoch: &'a str,
    pub item: &'a Json,
    pub commit_fence: i64,
    pub columns: HeldNoticeColumns,
    pub cards: &'a [QueueCard],
    pub failure_bounds_verified: bool,
    /// The unique `journal_items.sequence` for the status row at the failed
    /// bound (`kind='status'`, `owner_fence=fence`), if exactly one exists.
    pub status_sequence: Option<i64>,
    pub manual_stop: bool,
    pub extra_user_input: bool,
}

/// Return the allowed held notice or a stable rejection reason.
pub fn evaluate_held_notice(input: &HeldNoticeInput<'_>) -> Result<HeldNotice, &'static str> {
    let item = input.item;
    if item.str_at("failure_kind") != Some("usage_limit")
        || !matches!(item.str_at("source"), Some("auto-limit" | "manual"))
        || item.str_at("operation_id").is_none_or(str::is_empty)
        || item.get("queue_watch").is_some_and(Json::truthy)
        || item.get("target_review").is_some_and(Json::truthy)
        || item.get("missed_operation").is_some_and(Json::truthy)
        || item.get("require_cancel").is_some_and(Json::truthy)
    {
        return Err("item_precondition");
    }
    if !input.columns.all_present() {
        return Err("schema_drift");
    }
    if input.manual_stop {
        return Err("manual_stop");
    }
    if input.extra_user_input {
        return Err("extra_user_input");
    }
    let matching: Vec<&QueueCard> = input
        .cards
        .iter()
        .filter(|card| {
            card.session_id == input.session
                && card.epoch == input.epoch
                && !matches!(card.state.as_str(), "dispatched" | "withdrawn")
        })
        .collect();
    if matching.len() != 1 {
        return Err("queue_count");
    }
    let card = matching[0];
    if card.state != "waiting" || card.revision != Some(1) || card.message_id.is_empty() {
        return Err("card_state");
    }
    let (sequence, clean) = card.payload_state();
    let Some(sequence) = sequence.filter(|_| clean) else {
        return Err("payload");
    };
    let Some(receipt) = card.receipt.as_ref() else {
        return Err("receipt");
    };
    if receipt.caller_key != format!("trusted-local:orchestration:session:{}", input.session)
        || receipt.method != "agentSession.send"
        || receipt.status != "accepted"
    {
        return Err("receipt");
    }
    let Some(accepted) = receipt.accepted_at else {
        return Err("receipt");
    };
    if accepted >= input.commit_fence {
        return Err("fence");
    }
    if !input.failure_bounds_verified {
        return Err("failure_bounds");
    }
    let Some(expected_sequence) = sequence.checked_sub(1) else {
        return Err("status_sequence");
    };
    if input.status_sequence != Some(expected_sequence) {
        return Err("status_sequence");
    }
    Ok(HeldNotice {
        session: input.session.to_owned(),
        epoch: input.epoch.to_owned(),
        fence: input.commit_fence,
        key: card.message_id.clone(),
        sequence,
        accepted,
    })
}

/// Compatibility helper mirroring the Python `None` return on rejection.
pub fn allow_held_notice(input: &HeldNoticeInput<'_>) -> Option<HeldNotice> {
    evaluate_held_notice(input).ok()
}
