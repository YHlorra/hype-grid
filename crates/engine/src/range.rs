//! V3 spot grid. One persisted vacancy; historical FIFO costs still account
//! for every token, but cannot price a new order under this separate grant.
use crate::{
    candle::Candle,
    market::{Market, Side},
    order::{Fill, QuotePurpose as Purpose, Risk, Target as Due},
    signal::{Reason, Signal, Stage},
};
use rust_decimal::{Decimal as D, dec, prelude::ToPrimitive};
use serde::{Deserialize, Serialize};

pub const VERSION: &str = "range-v3/7d-6h-020/1";
use grid_strategy::range::{RangeError, RangeState};
pub(crate) const CLIP: D = dec!(0.20);

impl From<RangeError> for Risk {
    fn from(err: RangeError) -> Self {
        match err {
            RangeError::Stale => Risk::Stale,
            RangeError::Facts => Risk::Facts,
            RangeError::Quote => Risk::Quote,
        }
    }
}

/// Preserve the original flat V3 checkpoint while applying venue precision and funds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RangeGrid(pub(crate) RangeState);
impl RangeGrid {
    pub fn build(history: &[Candle]) -> Result<Self, Risk> {
        Ok(Self(RangeState::build(history)?))
    }
    pub fn valid(&self, at: i64) -> bool {
        self.0.valid(at)
    }
    pub fn built(&self) -> i64 {
        self.0.built()
    }
    pub(crate) fn update(
        &mut self,
        history: &std::collections::VecDeque<Candle>,
    ) -> Result<bool, Risk> {
        Ok(self.0.update(history.iter())?)
    }
    pub(crate) fn on_fill(&mut self, purpose: Purpose, limit: D, f: &Fill) {
        // Two estimators may build on the very same close. A late fill of
        // an old quote must settle but cannot move a different price grid.
        if let Purpose::Carry { level, .. } = purpose
            && self
                .0
                .price(level)
                .and_then(|p| crate::market::round_price(f.side, p, 2).ok())
                != Some(limit)
        {
            return;
        }
        if let Purpose::Range { built, level } | Purpose::Carry { built, level, .. } = purpose {
            self.0.observe_fill(built, level, (f.time, f.tid, f.oid));
        }
    }
    fn raw(&self, level: i8) -> D {
        self.0.price(level).expect("validated grid level")
    }
    fn quote(&self, level: i8) -> Option<(i8, Side, D)> {
        let side = match level.cmp(&self.0.vacancy()) {
            std::cmp::Ordering::Less => Side::Buy,
            std::cmp::Ordering::Greater => Side::Sell,
            std::cmp::Ordering::Equal => return None,
        };
        Some((level, side, self.0.price(level)?))
    }
    pub(crate) fn permits(&self, market: &Market, d: &Due) -> bool {
        let Purpose::Range { built, level } = d.purpose else {
            return false;
        };
        self.valid(d.time)
            && built == self.built()
            && d.qty > D::ZERO
            && d.qty <= CLIP
            && self.quote(level).is_some_and(|(_, side, raw)| {
                side == d.side && market.price(side, raw) == Ok(d.price)
            })
    }
    pub(crate) fn quotes(&self) -> impl Iterator<Item = (i8, Side, D)> + '_ {
        self.0.levels().filter_map(|level| self.quote(level))
    }
    pub fn display(&self, mut s: Signal) -> Result<Signal, Risk> {
        s.center = self.0.center().to_f64().ok_or(Risk::Facts)?;
        s.step = self.0.step().to_f64().ok_or(Risk::Facts)?;
        s.candidate_center = s.center;
        s.candidate_step = s.step;
        s.rebuild = s.close_ms == self.built();
        s.established = true;
        s.trend = 0;
        s.side = 0;
        s.stage = Stage::Open;
        s.reason = Reason::None;
        s.edge = 0.;
        s.quiet = 0;
        s.guard_quiet = 0;
        s.safe = 0;
        s.since = 0;
        s.dip_release = false;
        for i in 0..s.bids.len() {
            let n = (i + 1) as i8;
            s.bids[i] =
                crate::market::round_price(Side::Buy, self.raw(-n), 2).map_err(|_| Risk::Quote)?;
            s.asks[i] =
                crate::market::round_price(Side::Sell, self.raw(n), 2).map_err(|_| Risk::Quote)?;
        }
        Ok(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ledger::{Ledger, Limits, Lot, Token},
        market::mainnet_fixture,
        planner::Book,
        simulation::synthetic,
    };

    #[test]
    fn legacy_flat_range_checkpoint_stays_readable() {
        let json = r#"{"center":"65","ratio":"1.01","built":1800000,"hole":-1,"last_fill":null}"#;
        let grid: RangeGrid = serde_json::from_str(json).unwrap();
        assert!(grid.valid(1800000));
        assert_eq!(serde_json::to_string(&grid).unwrap(), json);
    }

    #[test]
    fn one_sided_below_cost_then_buy_back_with_a_fee_and_no_h_reserve() {
        let mut bars = (0..336).map(synthetic).collect::<Vec<_>>();
        for b in &mut bars {
            b.open = dec!(65);
            b.close = dec!(65);
            b.high = dec!(68);
            b.low = dec!(64);
        }
        let grid = RangeGrid::build(&bars).unwrap();
        let m = mainnet_fixture();
        let mut l = Ledger::new_live(
            "test".into(),
            Limits {
                cash: dec!(15),
                reserve: dec!(15),
                lower: dec!(50),
                upper: dec!(100),
                ..Limits::simulation()
            },
            vec![Lot {
                time: 1,
                source: "expensive".into(),
                qty: dec!(2),
                cost: dec!(160),
            }],
        )
        .unwrap();
        let mut model = crate::signal::Model::new("@107");
        for i in 0..=crate::WARMUP as u64 {
            let b = synthetic(i);
            let at = b.close_ms();
            model.push(b, at).unwrap();
        }
        let mut signal = model.signal().unwrap().clone();
        signal.close_ms = grid.built();
        signal.close = dec!(65);
        signal.dip_release = false;
        signal.side = -1;
        l.observe(&signal, true, true).unwrap();
        let book = Book {
            bid: dec!(64.999),
            ask: dec!(65.001),
            at: grid.built(),
        };
        assert!(l.halted());
        l.begin_range(grid);
        let plan = grid.targets(&l, &m, &l.simulated_account(), book).unwrap();
        assert!(plan.iter().any(|d| d.side == Side::Buy));
        let asks: Vec<_> = plan.into_iter().filter(|d| d.side == Side::Sell).collect();
        assert_eq!(asks.len(), 5);
        let mut wrong = asks[0].clone();
        wrong.qty = dec!(0.21);
        assert_eq!(
            l.prepare(&m, &l.simulated_account(), book.bounds(&l), wrong),
            Err(Risk::Protected)
        );
        let mut wrong = asks[0].clone();
        wrong.purpose = crate::ledger::Purpose::Grid.into();
        assert_eq!(
            l.prepare(&m, &l.simulated_account(), book.bounds(&l), wrong),
            Err(Risk::Protected)
        );
        let mut ids = Vec::new();
        for (i, d) in asks.iter().enumerate() {
            assert!(d.price < dec!(80));
            let id = l
                .prepare(&m, &l.simulated_account(), book.bounds(&l), d.clone())
                .unwrap();
            l.dispatch(&id).unwrap();
            l.ack(&id, 100 + i as u64).unwrap();
            ids.push(id);
        }
        let f = Fill {
            oid: 100,
            tid: 1,
            time: book.at + 1,
            side: Side::Sell,
            price: asks[0].price,
            qty: dec!(0.1),
            token: Token::USDC,
            fee: asks[0].price * dec!(0.00004),
        };
        assert!(l.fill(&ids[0], f.clone()).unwrap());
        assert!(!l.fill(&ids[0], f).unwrap());
        assert!(l.obligations().is_empty());
        assert_eq!(l.hype(), dec!(2.9));
        assert_eq!(l.range().unwrap().0.vacancy(), 0);
        for (i, id) in ids.iter().enumerate() {
            let q = l.order(id).unwrap().filled;
            l.terminal(id, i as u64 + 100, q).unwrap();
        }
        let next = Book {
            bid: dec!(66),
            ask: dec!(66.01),
            at: book.at + 100,
        };
        let rows = l
            .range()
            .unwrap()
            .targets(&l, &m, &l.simulated_account(), next)
            .unwrap();
        assert_eq!(rows[0].side, Side::Buy);
        assert!((rows[0].price - dec!(65)).abs() <= dec!(0.001));
        assert!(
            rows.iter()
                .all(|r| r.qty <= CLIP && r.price != asks[0].price)
        );
    }
}
