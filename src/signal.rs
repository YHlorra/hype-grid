//! H 1.0 decision semantics. Floating point is confined to the reference
//! indicators. Only integer milliticks cross the execution boundary.
use crate::{
    HOUR_MS, WARMUP,
    candle::{Candle, DataError, Hour},
    crash::CrashReference,
};
use rust_decimal::{Decimal, prelude::ToPrimitive};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    #[default]
    Open,
    Confirmed,
    Watch,
}
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Reason {
    #[default]
    None,
    Hour,
    Failed,
    Decay,
    Reclaim,
    Range,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Signal {
    pub market: String,
    pub close_ms: i64,
    pub close: Decimal,
    pub center: f64,
    pub step: f64,
    pub candidate_center: f64,
    pub candidate_step: f64,
    pub trend: i8,
    pub side: i8,
    pub stage: Stage,
    pub reason: Reason,
    pub rebuild: bool,
    pub dip_release: bool,
    pub atr_pct: f64,
    pub bb_lower: f64,
    pub bb_upper: f64,
    pub er: f64,
    pub bids: [Decimal; 4],
    pub asks: [Decimal; 4],
    pub edge: f64,
    pub since: i64,
    pub safe: u64,
    pub guard_quiet: u64,
    pub quiet: u8,
    pub established: bool,
}

fn efficiency(prices: &[f64]) -> f64 {
    let path = prices.windows(2).map(|w| (w[1] - w[0]).abs()).sum::<f64>();
    if path == 0. {
        0.
    } else {
        (prices[prices.len() - 1] - prices[0]).abs() / path
    }
}

fn range(prices: &[f64], step: f64) -> bool {
    let lo = prices.iter().copied().fold(f64::INFINITY, f64::min);
    let hi = prices.iter().copied().fold(0., f64::max);
    if prices.len() != 12 || hi < lo * (1. + step) || efficiency(prices) > 0.35 {
        return false;
    }
    let mid = (lo + hi) / 2.;
    let mut last = None;
    let mut crosses = 0;
    for &p in prices.iter().filter(|&&p| p != mid) {
        let sign = p > mid;
        if last.replace(sign).is_some_and(|s| s != sign) {
            crosses += 1;
        }
    }
    crosses >= 2
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Guard {
    side: i8,
    stage: Stage,
    edge: f64,
    step: f64,
    since: i64,
    safe: u64,
    quiet: u64,
    prices: Vec<f64>,
}
impl Guard {
    fn advance(
        &mut self,
        now: &Candle,
        history: &VecDeque<Candle>,
        trend: i8,
        step: f64,
    ) -> Reason {
        let p = now.px();
        if trend != 0 && trend != self.side {
            let prior = history.iter().rev().take(12);
            let edge = if trend < 0 {
                prior.map(|b| b.low).min()
            } else {
                prior.map(|b| b.high).max()
            };
            *self = Self {
                side: trend,
                stage: Stage::Confirmed,
                edge: edge.unwrap().to_f64().unwrap(),
                step,
                since: now.close_ms(),
                ..Self::default()
            };
            return Reason::Hour;
        }
        if self.side == 0 {
            return Reason::None;
        }
        if self.prices.len() == 12 {
            self.prices.remove(0);
        }
        self.prices.push(p);
        let outside = (p - self.edge) * f64::from(self.side) > 0.;
        let failed = outside && self.safe > 0;
        self.safe = if outside { 0 } else { self.safe + 1 };
        self.quiet = if trend != 0 { 0 } else { self.quiet + 1 };
        if trend != 0 || (self.stage == Stage::Watch && failed) {
            if self.stage == Stage::Confirmed {
                return Reason::None;
            }
            self.stage = Stage::Confirmed;
            return if trend != 0 {
                Reason::Hour
            } else {
                Reason::Failed
            };
        }
        let mut reason = Reason::None;
        if self.stage == Stage::Confirmed {
            let mut prices = [p; 5];
            for (i, b) in history.iter().rev().take(4).enumerate() {
                prices[3 - i] = b.px();
            }
            if efficiency(&prices) <= 0.45 || (p - prices[0]) * f64::from(self.side) < 0. {
                self.stage = Stage::Watch;
                reason = Reason::Decay;
            }
        }
        let release = if self.safe >= 2 {
            Reason::Reclaim
        } else if range(&self.prices, self.step) {
            Reason::Range
        } else {
            return reason;
        };
        *self = Self::default();
        release
    }
}

struct Indicators {
    center: f64,
    step: f64,
    direction: i8,
    atr_pct: f64,
    lower: f64,
    upper: f64,
    er: f64,
}

// The original CLI seeds from the previous decision's 685-bar window. The
// window moves every call. Reusing a lifetime Wilder accumulator changes bits.
fn indicators(hours: &VecDeque<Hour>, start: i64) -> Result<Indicators, DataError> {
    let mut ema = 0.;
    let mut atr = 0.;
    let mut total = 0.;
    let mut centers = [0.; 4];
    let mut prices = [0.; 20];
    let mut prev = None;
    let mut n = 0;
    for h in hours.iter().filter(|h| h.time - HOUR_MS >= start) {
        let c = h.close;
        let last = prev.replace(c).unwrap_or(c);
        let tr = h.high.max(last) - h.low.min(last);
        ema = match n {
            0..=10 => ema + c,
            11 => (ema + c) / 12.,
            _ => (2.0_f64 / 13.).mul_add(c, (1. - 2. / 13.) * ema),
        };
        atr = match n {
            0..=12 => atr + tr,
            13 => (atr + tr) / 14.,
            _ => (13. * atr + tr) / 14.,
        };
        centers[n % 4] = ema;
        total = total - prices[n % 20] + c;
        prices[n % 20] = c;
        n += 1;
        if n % 320 == 0 {
            total = (0..20).map(|i| prices[(n + i) % 20]).sum();
        }
    }
    if n < 20 {
        return Err(DataError::Warmup);
    }
    prices.rotate_left(n % 20);
    let mean = total / 20.;
    let sigma = (prices.iter().map(|p| (p - mean) * (p - mean)).sum::<f64>() / 20.).sqrt();
    let (lower, upper) = (mean - 2. * sigma, mean + 2. * sigma);
    let er = efficiency(&prices[7..]);
    let close = prices[19];
    let step = (0.92 * atr / close)
        .max((upper - lower) / 2. / (4. * ema))
        .clamp(0.011, 0.036);
    let slope = ema - centers[n % 4];
    let direction = if er >= 0.55 && slope.abs() >= 0.75 * atr {
        if slope > 0. { 1 } else { -1 }
    } else {
        0
    };
    Ok(Indicators {
        center: ema,
        step,
        direction,
        atr_pct: atr / close * 100.,
        lower,
        upper,
        er,
    })
}

fn levels(center: f64, step: f64) -> Result<([Decimal; 4], [Decimal; 4]), DataError> {
    let mut bids = [Decimal::ZERO; 4];
    let mut asks = bids;
    for i in 0..4 {
        let factor = (1. + step).powi(i as i32 + 1);
        bids[i] = Decimal::new(((center / factor) / 0.001 + 1e-9).floor() as i64, 3);
        asks[i] = Decimal::new(((center * factor) / 0.001 - 1e-9).ceil() as i64, 3);
        if bids[i] <= Decimal::ZERO
            || bids[i] >= asks[i]
            || (i > 0 && (bids[i] >= bids[i - 1] || asks[i] <= asks[i - 1]))
        {
            return Err(DataError::Grid);
        }
    }
    Ok((bids, asks))
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct DecisionState {
    grid: Option<(f64, f64)>,
    trend: i8,
    quiet: u8,
    guard: Guard,
    last: Option<Signal>,
}

impl DecisionState {
    fn decide(
        &mut self,
        now: &Candle,
        prior: &VecDeque<Candle>,
        x: Indicators,
    ) -> Result<Signal, DataError> {
        let hourly = now.close_ms() % HOUR_MS == 0;
        let mut first = self.last.is_none();
        let old = self.trend;
        if (first || hourly) && x.direction != 0 {
            self.trend = x.direction;
            self.quiet = 0;
        } else if hourly && self.trend != 0 {
            self.quiet += 1;
            if self.quiet >= 2 {
                self.trend = 0;
                self.quiet = 0;
                first = true;
            }
        }
        let reset = first
            || hourly
                && self.grid.is_none_or(|(c, s)| {
                    (x.center / c - 1.).abs() >= s || (x.step / s - 1.).abs() >= 0.2
                });
        let prev = self.guard.side;
        let reason = if let Some((_, step)) = self.grid {
            self.guard.advance(now, prior, self.trend, step)
        } else if old != self.trend && self.trend != 0 {
            Reason::Hour
        } else {
            Reason::None
        };
        let released = prev != 0 && self.guard.side == 0;
        let rebuild = self.guard.side == 0 && self.trend == 0 && (reset || released);
        if rebuild {
            self.grid = Some((x.center, x.step));
        }
        let (center, step) = self.grid.unwrap_or((x.center, x.step));
        let (bids, asks) = levels(center, step)?;
        let g = &self.guard;
        let (side, stage) = if self.grid.is_some() {
            (g.side, g.stage)
        } else {
            (self.trend, Stage::Confirmed)
        };
        let signal = Signal {
            market: now.market.clone(),
            close_ms: now.close_ms(),
            close: now.close,
            center,
            step,
            candidate_center: x.center,
            candidate_step: x.step,
            trend: self.trend,
            side,
            stage,
            reason,
            rebuild,
            dip_release: rebuild && prev < 0 && released,
            atr_pct: x.atr_pct,
            bb_lower: x.lower,
            bb_upper: x.upper,
            er: x.er,
            bids,
            asks,
            edge: g.edge,
            since: g.since,
            safe: g.safe,
            guard_quiet: g.quiet,
            quiet: self.quiet,
            established: self.grid.is_some(),
        };
        self.last = Some(signal.clone());
        Ok(signal)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    market: String,
    history: VecDeque<Candle>,
    hours: VecDeque<Hour>,
    state: DecisionState,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Checkpoint {
    version: u8,
    market: String,
    state: DecisionState,
    checksum: String,
}

impl Model {
    pub fn new(market: impl Into<String>) -> Self {
        Self {
            market: market.into(),
            history: VecDeque::with_capacity(WARMUP + 1),
            hours: VecDeque::with_capacity(WARMUP / 2 + 1),
            state: DecisionState::default(),
        }
    }
    pub fn signal(&self) -> Option<&Signal> {
        self.state.last.as_ref()
    }
    pub fn crash_reference(&self) -> Result<CrashReference, DataError> {
        CrashReference::from_hours(&self.hours)
    }
    pub fn history(&self) -> &VecDeque<Candle> {
        &self.history
    }
    pub fn push(&mut self, bar: Candle, observed_ms: i64) -> Result<Option<Signal>, DataError> {
        bar.validate(&self.market, observed_ms)?;
        if let Some(last) = self.history.back() {
            if last.start == bar.start {
                return if *last == bar {
                    Ok(self.state.last.clone())
                } else {
                    Err(DataError::Conflict)
                };
            }
            if last.close_ms() != bar.start {
                return Err(DataError::Gap);
            }
        }
        let hourly = bar.close_ms() % HOUR_MS == 0 && !self.history.is_empty();
        if hourly {
            self.hours
                .push_back(Hour::join(self.history.back().unwrap(), &bar)?);
        }
        if self.history.len() >= WARMUP {
            let mut next = self.state.clone();
            let result = indicators(&self.hours, self.history[0].start)
                .and_then(|x| next.decide(&bar, &self.history, x));
            if let Err(err) = result {
                if hourly {
                    self.hours.pop_back();
                }
                return Err(err);
            }
            self.state = next;
        }
        if self.history.len() > WARMUP {
            self.history.pop_front();
        }
        self.history.push_back(bar);
        while self
            .hours
            .front()
            .is_some_and(|h| h.time - HOUR_MS < self.history[0].start)
        {
            self.hours.pop_front();
        }
        Ok(self.state.last.clone())
    }
    fn checksum(&self) -> Result<String, DataError> {
        let payload = serde_json::to_vec(&("H/2", &self.market, &self.state, &self.history))
            .map_err(|_| DataError::Checkpoint)?;
        Ok(format!("{:x}", Sha256::digest(payload)))
    }
    pub fn checkpoint(&self) -> Result<Vec<u8>, DataError> {
        if self.state.last.is_none() {
            return Err(DataError::Warmup);
        }
        serde_json::to_vec(&Checkpoint {
            version: 2,
            market: self.market.clone(),
            state: self.state.clone(),
            checksum: self.checksum()?,
        })
        .map_err(|_| DataError::Checkpoint)
    }
    /// Caller supplies a trusted, overlapping history, and the expected market.
    pub fn restore(
        market: &str,
        bytes: &[u8],
        history: &[Candle],
        now: i64,
    ) -> Result<Self, DataError> {
        if bytes.len() > 16384 || history.len() != WARMUP + 1 {
            return Err(DataError::Checkpoint);
        }
        let ck: Checkpoint = serde_json::from_slice(bytes).map_err(|_| DataError::Checkpoint)?;
        if ck.version != 2 || ck.market != market {
            return Err(DataError::Checkpoint);
        }
        let mut model = Self::new(market);
        for b in history {
            model.push(b.clone(), now)?;
        }
        model.state = ck.state;
        let last = model.signal().ok_or(DataError::Checkpoint)?;
        if last.close_ms != history[WARMUP].close_ms()
            || last.market != market
            || last.close != history[WARMUP].close
            || model.checksum()? != ck.checksum
        {
            return Err(DataError::Checkpoint);
        }
        if now - last.close_ms > 72 * HOUR_MS {
            return Err(DataError::Gap);
        }
        Ok(model)
    }
}
