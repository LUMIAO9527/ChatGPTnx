//! Native desktop shell for ChatGPTnx v3.0 (milestone C-2b-1a).
//!
//! This crate contains the testable service core, replaceable ports, the
//! explicit 88-method desktop bridge contract, and build-time embedded UI
//! assets. The native WebView2/tray host is added in later batches.
#![deny(unsafe_op_in_unsafe_fn)]

pub mod assets;
pub mod bridge;
pub mod ports;
pub mod service;

pub use assets::PRODUCT_VERSION;
pub use bridge::{bridge_adapter_js, Bridge, MethodSpec, ParamSpec, ParamType, METHODS};
pub use service::{CancelOutcome, CancelToken, CommandError, FocusGuard, Service, StaleResult};
