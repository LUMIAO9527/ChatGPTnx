//! Read-only provider billing connections and first-party API cost estimates.
#![deny(unsafe_op_in_unsafe_fn)]

mod adapter;
mod credentials;
mod http;
mod model;
mod official;
mod official_prices;
mod pricing;
pub mod proxy;
pub mod refresh_schedule;

pub use adapter::{Adapter, Connection, ProviderClient, Refresh, Status};
pub use http::parse_retry_after;
pub use model::*;
pub use pricing::*;
