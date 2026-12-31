//! Public compatibility surface. Use grid-engine for deterministic offline work.
pub mod flexible;
pub use grid_engine::{
    BAR_INTERVAL, BAR_MS, CHECKPOINT_BARS, HOUR_MS, MAX_CHECKPOINT_AGE_MS, WARMUP, authority,
    candle, crash, ledger, market, planner, range, signal, simulation, unix_ms,
};
#[cfg(feature = "app")]
pub use grid_engine::{execution, reconcile};
#[cfg(feature = "app")]
pub use grid_exchange::{feed, venue};
#[cfg(feature = "app")]
pub use grid_signer as bridge;
#[cfg(feature = "app")]
pub use grid_store as store;
