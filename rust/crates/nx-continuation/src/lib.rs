//! Pure-Rust continuation domain for ChatGPTnx v3.0.
//!
//! This crate ports the proven ownership classifier, `#133` safety invariants,
//! the append-only `send_once.jsonl` claim ledger, the persisted
//! `continuation.json` compatibility layer, switch-fence guards and the
//! read-only presenter. Adapter I/O (SQLite/Orca CLI/desktop pipe) is supplied
//! by the native host crates in the full-Rust architecture; every safety rule
//! here is deterministic and covered by synthetic fixtures.
#![forbid(unsafe_code)]

pub mod held_notice;
pub mod machine;
pub mod model;
pub mod ownership;
pub mod policy;
pub mod presenter;
pub mod store;
pub mod switch;

pub use model::{
    before_json, explain_failure, invalid_detection, is_expired, legacy_native, stage_timings,
    Ownership, ReasonCode, SwitchFact, TaskRow,
};
pub use ownership::{
    classify_ownership, dispatch_ownership, is_native_role, is_nx_orca_role, is_orca_originator,
    split_client_owned_events, DispatchContextRow, DispatchOwnership, OrcaDispatchSource,
    OwnershipDecision,
};
pub use policy::{
    explain, reason_of, recheck, source_reason, ContinuationError, Failure, ReviewAttempts,
};
