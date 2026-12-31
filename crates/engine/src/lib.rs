//! Orders, reservations, settlement and replay. No transport, database or signer.
pub use grid_strategy::{
    BAR_INTERVAL, BAR_MS, CHECKPOINT_BARS, HOUR_MS, MAX_CHECKPOINT_AGE_MS, WARMUP, candle, crash,
    signal,
};
pub mod authority;
pub mod carry;
pub mod evidence;
pub mod execution;
pub mod ledger;
pub mod market;
mod order;
pub mod planner;
pub mod range;
pub mod reconcile;
pub mod simulation;

pub fn hex_id(s: &str, digits: usize) -> bool {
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
