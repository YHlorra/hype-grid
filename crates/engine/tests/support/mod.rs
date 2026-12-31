use grid_engine::{
    BAR_MS,
    signal::{Reason, Signal, Stage},
};
use rust_decimal::dec;

pub fn signal(bar: i64) -> Signal {
    Signal {
        market: "@107".into(),
        close_ms: bar * BAR_MS,
        close: dec!(82),
        center: 82.,
        step: 0.012,
        candidate_center: 82.,
        candidate_step: 0.012,
        trend: 0,
        side: 0,
        stage: Stage::Open,
        reason: Reason::None,
        rebuild: false,
        dip_release: false,
        atr_pct: 1.,
        bb_lower: 80.,
        bb_upper: 84.,
        er: 0.,
        bids: [dec!(81), dec!(80), dec!(79), dec!(78)],
        asks: [dec!(83), dec!(84), dec!(85), dec!(86)],
        edge: 0.,
        since: 0,
        safe: 0,
        guard_quiet: 0,
        quiet: 0,
        established: true,
    }
}
