//! Read-only loopback API. No venue, signer or command channel.
use grid_view as view;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
type Api<T> = std::result::Result<T, axum::http::StatusCode>;
mod candles;
pub mod hosted;
pub mod monitor;
mod server;
pub use server::simulation;
