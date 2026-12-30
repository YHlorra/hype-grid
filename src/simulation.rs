//! Deterministic offline venue. A close crossing is observable from the
//! prefix. Intrabar order, queue position and depth are deliberately unknown.
use crate::{
    BAR_INTERVAL, BAR_MS, HOUR_MS,
    candle::{Candle, DataError},
    crash::Circuit,
    ledger::{Due, Fill, Ledger, Limits, Lot, Phase, Risk, Token},
    market::{Side, mainnet_fixture},
    planner::{Book, should_cancel},
    signal::{Model, Signal},
};
use rust_decimal::{Decimal as D, dec};
use serde::{Deserialize, Serialize};

#[derive(Debug, thiserror::Error)]
pub enum SimulationError {
    #[error(transparent)]
    Data(#[from] DataError),
    #[error(transparent)]
    Risk(#[from] Risk),
    #[error("invalid simulation state")]
    State,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Assumption {
    Normal,
    Stress,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Paper {
    pub ledger: Ledger,
    pub circuit: Circuit,
    pub scenario: Assumption,
    oid: u64,
    tid: u64,
    reset: bool,
}
#[derive(Debug, Clone)]
pub struct Simulation {
    pub model: Model,
    pub paper: Paper,
}
#[derive(Serialize, Deserialize)]
struct Saved {
    paper: Paper,
    history: Vec<Candle>,
    checkpoint: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Changes {
    pub fills: u32,
    pub cancelled: u32,
    pub placed: u32,
    pub paired: u32,
    pub recovered: bool,
}

impl Simulation {
    pub fn new(
        limits: Limits,
        lots: Vec<Lot>,
        scenario: Assumption,
    ) -> Result<Self, SimulationError> {
        let ledger = Ledger::new("offline:HYPE/USDC".to_owned(), limits, lots)?;
        Ok(Self {
            model: Model::new("@107"),
            paper: Paper {
                ledger,
                circuit: Circuit::default(),
                scenario,
                oid: 0,
                tid: 0,
                reset: false,
            },
        })
    }
    pub fn demo(scenario: Assumption) -> Self {
        let mut l = Limits::simulation();
        if scenario == Assumption::Stress {
            l.fee = dec!(0.0008);
        }
        Self::new(
            l,
            vec![Lot {
                time: 1,
                source: "paper-opening".to_owned(),
                qty: dec!(2),
                cost: dec!(120),
            }],
            scenario,
        )
        .expect("valid simulation preset")
    }
    pub fn save(&self) -> Result<Vec<u8>, SimulationError> {
        let saved = Saved {
            paper: self.paper.clone(),
            history: self.model.history().iter().cloned().collect(),
            checkpoint: String::from_utf8(self.model.checkpoint()?)
                .map_err(|_| SimulationError::State)?,
        };
        serde_json::to_vec(&saved).map_err(|_| SimulationError::State)
    }
    pub fn restore(bytes: &[u8]) -> Result<Self, SimulationError> {
        let Saved {
            paper,
            history,
            checkpoint,
        } = serde_json::from_slice(bytes).map_err(|_| SimulationError::State)?;
        let model = Model::restore(
            "@107",
            checkpoint.as_bytes(),
            &history,
            paper.ledger.last_close(),
        )?;
        if model
            .signal()
            .is_none_or(|s| s.close_ms != paper.ledger.last_close())
        {
            return Err(SimulationError::State);
        }
        paper.ledger.limits().validate()?;
        paper.ledger.available(&paper.ledger.simulated_account())?;
        Ok(Self { paper, model })
    }
    /// Call on a private copy and commit it before publishing. No external I/O.
    pub fn advance(&mut self, b: Candle) -> Result<Option<Changes>, SimulationError> {
        let at = b.close_ms();
        if self.model.history().back() == Some(&b) {
            return Ok(None);
        }
        let prior = if at % HOUR_MS == 0 && self.model.history().len() >= crate::WARMUP {
            Some(self.model.crash_reference()?)
        } else {
            None
        };
        let Some(s) = self.model.push(b.clone(), at)? else {
            return Ok(None);
        };
        let mut changes = Changes::default();
        let p = &mut self.paper;
        // Previously resting orders have price priority over the reaction to this close.
        p.match_close(&b, &mut changes)?;
        let was_crash = p.circuit.active.is_some();
        if let Some(prior) = prior {
            p.circuit.closed(&prior, b.close, at)?;
        }
        p.circuit
            .book(&self.model.crash_reference()?, b.close, at, true)?;
        let crash = p.circuit.active.is_some();
        changes.recovered = was_crash && !crash;
        p.ledger.set_crash(crash);
        p.ledger.observe(&s, true, crash)?;
        p.reset |= s.rebuild || changes.recovered;
        let book = Book {
            bid: b.close - dec!(0.001),
            ask: b.close + dec!(0.001),
            at,
        };
        p.plan(&s, book, &mut changes)?;
        p.ledger.available(&p.ledger.simulated_account())?;
        Ok(Some(changes))
    }
}

impl Paper {
    fn accept(&mut self, id: &str) -> Result<(), Risk> {
        self.ledger.dispatch(id)?;
        self.oid += 1;
        self.ledger.ack(id, self.oid)
    }
    fn match_close(&mut self, b: &Candle, c: &mut Changes) -> Result<(), Risk> {
        let stress = self.scenario == Assumption::Stress;
        let mut capacity =
            (b.volume / if stress { dec!(10000) } else { dec!(1000) }).trunc_with_scale(2);
        let margin = if stress { dec!(0.002) } else { D::ZERO };
        let mut eligible: Vec<_> = self
            .ledger
            .active()
            .filter(|o| {
                o.phase == Phase::Open
                    && o.created <= b.start
                    && match o.side {
                        Side::Buy => b.close < o.price * (D::ONE - margin),
                        Side::Sell => b.close > o.price * (D::ONE + margin),
                    }
            })
            .cloned()
            .collect();
        eligible.sort_by_key(|o| {
            (
                if o.side == Side::Buy {
                    -o.price
                } else {
                    o.price
                },
                o.oid,
            )
        });
        for o in eligible {
            if capacity <= D::ZERO {
                break;
            }
            let qty = o.remaining().min(capacity);
            let rate = self.ledger.limits().fee;
            let (token, fee) = match o.side {
                Side::Buy => (Token::HYPE, qty * rate),
                Side::Sell => (Token::USDC, qty * o.price * rate),
            };
            self.tid += 1;
            let f = Fill {
                oid: o.oid.ok_or(Risk::Ownership)?,
                tid: self.tid,
                time: b.end,
                side: o.side,
                price: o.price,
                qty,
                fee,
                token,
            };
            if self.ledger.fill(&o.id, f)? {
                c.fills += 1;
                capacity -= qty;
            }
        }
        Ok(())
    }
    fn plan(&mut self, s: &Signal, book: Book, c: &mut Changes) -> Result<(), Risk> {
        let m = mainnet_fixture();
        let mut targets: Vec<Due> = vec![];
        let rebuild = self.reset && !self.ledger.halted() && s.side == 0;
        let mut cancel = vec![];
        if rebuild {
            // Compute the full replacement against an isolated view with old
            // reservations released. The real ledger retains them until ack.
            let mut freed = self.ledger.clone();
            let retire = freed.active().cloned().collect::<Vec<_>>();
            for o in retire {
                freed.terminal(&o.id, o.oid.ok_or(Risk::Ownership)?, o.filled)?;
            }
            targets = freed.grid(&m, &freed.simulated_account(), book, s)?;
            let candidates = self
                .ledger
                .active()
                .filter(|o| should_cancel(o, s.side, self.ledger.halted(), self.reset));
            let (remaining, retired) = crate::planner::diff_orders(candidates, targets);
            targets = remaining;
            for o in retired {
                cancel.push((o.id.clone(), o.oid.ok_or(Risk::Ownership)?, o.filled));
            }
        } else {
            for o in self.ledger.active() {
                if !should_cancel(o, s.side, self.ledger.halted(), self.reset) {
                    continue;
                }
                cancel.push((o.id.clone(), o.oid.ok_or(Risk::Ownership)?, o.filled));
            }
        }
        for (id, oid, filled) in cancel {
            self.ledger.cancel(&id, oid)?;
            self.ledger.terminal(&id, oid, filled)?;
            c.cancelled += 1;
        }
        if rebuild {
            for t in targets {
                let id = self.ledger.prepare(
                    &m,
                    &self.ledger.simulated_account(),
                    book.bounds(&self.ledger),
                    t,
                )?;
                self.accept(&id)?;
                c.placed += 1;
            }
            self.reset = false;
        } else if s.side == 0 && !self.ledger.halted() {
            for side in [Side::Sell, Side::Buy] {
                if let Some(id) =
                    self.ledger
                        .prepare_pair(&m, &self.ledger.simulated_account(), book, s, side)?
                {
                    self.accept(&id)?;
                    c.placed += 1;
                    c.paired += 1;
                }
            }
        }
        Ok(())
    }
}

/// Repeatable synthetic scenario, never presented as observed market data.
/// Each bar has its own deterministic seed, so restart needs no RNG state.
pub fn synthetic(index: u64) -> Candle {
    fn px(i: u64) -> D {
        let mut x = i.wrapping_add(7).wrapping_mul(0x9E3779B97F4A7C15);
        x = (x ^ (x >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
        let t = i as f64;
        let v = 78.
            + 3.2 * (t * 0.067).sin()
            + 1.35 * (t * 0.33).cos()
            + 0.8 * (t * 0.137).sin()
            + ((x >> 32) as f64 / u32::MAX as f64 - 0.5) * 1.7;
        D::new((v * 1000.).round() as i64, 3)
    }
    let open = px(index);
    let close = px(index + 1);
    let start = 1_767_225_600_000_i64 + index as i64 * BAR_MS;
    let delta = D::new(100 + (index * 37 % 510) as i64, 3);
    Candle {
        market: "@107".into(),
        interval: BAR_INTERVAL.into(),
        start,
        end: start + BAR_MS - 1,
        open,
        close,
        low: open.min(close) - delta,
        high: open.max(close) + delta,
        volume: D::from(500 + (index * 61 % 2900)),
        trades: 300 + index % 120,
    }
}
