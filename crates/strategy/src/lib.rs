//! Closed-bar decisions only. No wallet, transport, storage or position sizing.
pub mod candle;
pub mod crash;
pub mod range;
pub mod signal;

pub const BAR_INTERVAL: &str = "30m";
pub const HOUR_MS: i64 = 60 * 60 * 1_000;
pub const BAR_MS: i64 = HOUR_MS / 2;
pub const WARMUP: usize = 684;
pub const CHECKPOINT_BARS: usize = WARMUP + 1;
pub const MAX_CHECKPOINT_AGE_MS: i64 = 72 * HOUR_MS;
