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

pub const BAR_INTERVAL: &str = "30m";
pub const HOUR_MS: i64 = 60 * 60 * 1_000;
pub const BAR_MS: i64 = HOUR_MS / 2;
pub const WARMUP: usize = 684;
pub const CHECKPOINT_BARS: usize = WARMUP + 1;
pub const MAX_CHECKPOINT_AGE_MS: i64 = 72 * HOUR_MS;

pub(crate) fn hex_id(s: &str, digits: usize) -> bool {
    s.strip_prefix("0x").is_some_and(|hex| {
        hex.len() == digits
            && hex.bytes().all(|c| c.is_ascii_hexdigit())
            && hex.bytes().any(|c| c != b'0')
    })
}

pub fn unix_ms() -> Option<i64> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
}
