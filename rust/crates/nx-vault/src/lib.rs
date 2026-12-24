//! Native vault layer for ChatGPTnx v3.0.
//!
//! The crate owns the on-disk compatibility formats (`auth.json`, encrypted
//! snapshots, `accounts.txt`, `settings` and the encrypted account vault),
//! current-user Windows DPAPI without any PowerShell hop, atomic replacement
//! with crash-safe rollback semantics, and the pure quota/relay policy.
//!
//! The JSON module is a small zero-dependency encoder/decoder whose documents
//! are wire-compatible with `serde_json` / Python `json` for the formats above.
#![deny(unsafe_op_in_unsafe_fn)]

pub mod account_date;
pub mod accounts;
pub mod atomic;
pub mod base64;
pub mod credential;
pub mod error;
pub mod json;
pub mod quota;
pub mod settings;
pub mod sha256;
pub mod vault;
mod win32;

pub use atomic::exclusive_file_lock;
pub use credential::{
    account_identity_key, commit_fence_ms, content_fingerprint, credential_facts,
    decode_credential_bytes, encode_credential_bytes, exclusive_store_lock, fingerprint,
    live_credential, parse_credential, read_credential_bytes, write_credential_bytes,
    CredentialFacts, FORMAT_KEY,
};
pub use error::{Error, Result};
pub use json::Json;
pub use win32::{random_hex, FileLock};
