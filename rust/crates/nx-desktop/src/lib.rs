//! Native desktop shell for ChatGPTnx v3.0 (milestone C-2b-1b).
//!
//! This crate contains the testable service core, replaceable ports, the
//! explicit 88-method desktop bridge contract, build-time embedded UI assets,
//! read-only SQLite access, and Orca continuation read wiring. The native
//! WebView2/tray host is added in later batches.
#![deny(unsafe_op_in_unsafe_fn)]

pub mod account_switch;
pub mod assets;
pub mod bridge;
pub mod login;
pub mod orca_read;
pub mod ports;
pub mod quota_net;
pub mod resume_dispatch;
pub mod service;
pub mod sqlite_ro;
pub mod vault_store;

pub use assets::PRODUCT_VERSION;
pub use bridge::{bridge_adapter_js, Bridge, MethodSpec, ParamSpec, ParamType, METHODS};
pub use orca_read::{valid_profile_id, OrcaRead, OrcaReadError, ProfileState};
pub use service::{CancelOutcome, CancelToken, CommandError, FocusGuard, Service, StaleResult};
pub use sqlite_ro::{
    ReadOnlyConnection, SqlRow, SqlValue, SqliteError, SqliteLibrary, SqliteRead,
    SqliteReadSession, Winsqlite3,
};
