//! Read-only provider billing connections and first-party API cost estimates.
#![deny(unsafe_op_in_unsafe_fn)]

mod adapter;
mod credentials;
mod http;
mod model;
mod official;
mod official_prices;
mod pricing;

pub use adapter::{Adapter, Connection, ProviderClient, Refresh, Status};
pub use model::*;
pub use pricing::*;
