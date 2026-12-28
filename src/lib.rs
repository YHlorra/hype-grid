#![forbid(unsafe_code)]
//! Deterministic strategy and accounting. No network or wallet is needed here.

pub mod authority;
#[cfg(feature = "app")]
pub mod bridge;
pub mod candle;
pub mod crash;
#[cfg(feature = "app")]
pub mod execution;
#[cfg(feature = "app")]
pub mod feed;
pub mod ledger;
pub mod market;
pub mod planner;
#[cfg(feature = "app")]
pub mod reconcile;
pub mod signal;
pub mod simulation;
#[cfg(feature = "app")]
pub mod store;
#[cfg(feature = "app")]
pub mod venue;

pub const BAR_MS: i64 = 1_800_000;
pub const HOUR_MS: i64 = 2 * BAR_MS;
pub const WARMUP: usize = 684;
