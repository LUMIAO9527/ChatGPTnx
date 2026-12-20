//! Standalone native cloud relay for ChatGPTnx v3.0.
//!
//! The crate uses only the Rust standard library. It serves the reviewed mobile
//! assets and forwards end-to-end encrypted host/mobile traffic without being
//! able to decrypt or forge payloads.
#![deny(unsafe_op_in_unsafe_fn)]

pub mod assets;
pub mod crypto;
pub mod json;
pub mod ws;

mod http;
mod pages;
mod server;

pub use server::{install_sighup, parse_origin, Config, Relay, Running};
