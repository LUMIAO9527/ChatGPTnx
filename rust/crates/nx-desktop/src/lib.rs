//! Native desktop shell for ChatGPTnx.
//!
//! This crate contains the testable service core, replaceable ports, the
//! explicit 88-method desktop bridge contract, build-time embedded UI assets,
//! read-only SQLite access, Orca continuation read wiring, Windows lifecycle,
//! tray/geometry/focus policy and the WebView2 host contract.
#![deny(unsafe_op_in_unsafe_fn)]

pub mod account_switch;
pub mod assets;
pub mod bridge;
pub mod codex_fetch;
mod codex_cli_resume;
mod continuation_exec;
pub mod continuation_shadow;
mod desktop_resume;
pub mod legacy_profile;
pub mod lifecycle;
pub mod login;
pub mod orca_read;
pub mod panel_focus;
pub mod ports;
pub mod quota_net;
pub mod resume_dispatch;
pub mod service;
pub mod shell;
pub mod sqlite_ro;
mod switch_timing;
pub mod vault_store;
pub mod webview_host;

pub use assets::PRODUCT_VERSION;
pub use bridge::{bridge_adapter_js, Bridge, MethodSpec, ParamSpec, ParamType, METHODS};
pub use lifecycle::{
    acquire_single_instance, evaluate_location, parse_cli, resolve_root, run_once, CliOptions,
    Environment, FileId, FileIdentitySource, LocationDecision, LocationIssue, LocationResolution,
    OnceStatus, StartupMode, SystemFileIdentity,
};
pub use orca_read::{valid_profile_id, OrcaRead, OrcaReadError, ProfileState};
pub use service::{CancelOutcome, CancelToken, CommandError, FocusGuard, Service, StaleResult};
pub use shell::{
    Appearance, CloseAction, FocusGuardController, GuardObservation, NativeAppearance, PanelView,
    QuitAction, ShellActivity, TrayController, WindowMaterial,
};
pub use sqlite_ro::{
    ReadOnlyConnection, SqlRow, SqlValue, SqliteError, SqliteLibrary, SqliteRead,
    SqliteReadSession, Winsqlite3,
};

mod maintenance;
pub mod mobile_http;
pub mod mobile_listener;
pub mod mobile_ws;
pub mod relay_client;
pub mod uninstaller;
mod update_state;
pub mod updater;

mod mobile_adapters;
#[cfg(windows)]
pub mod relay_winhttp;

pub mod remote_input;
pub mod remote_media;

pub mod remote_media_channel;
