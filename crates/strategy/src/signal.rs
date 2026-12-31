//! H 1.0 decision semantics. Floating point is confined to the reference
//! indicators. Only integer milliticks cross the execution boundary.
use crate::{
    CHECKPOINT_BARS, HOUR_MS, MAX_CHECKPOINT_AGE_MS, WARMUP,
    candle::{Candle, DataError, Hour},
    crash::CrashReference,
};
use rust_decimal::{Decimal, prelude::ToPrimitive};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;

const EMA_HOURS: usize = 12;
const ATR_HOURS: usize = 14;
const BAND_HOURS: usize = 20;
const BAND_RESUM_INTERVAL: usize = 320;
const EFFICIENCY_HOURS: usize = 12;
const SLOPE_HOURS: usize = 3;
const CHANNEL_BARS: usize = 12;
const RANGE_BARS: usize = 12;
const DECAY_BARS: usize = 4;
const RANGE_ER: f64 = 0.35;
const DECAY_ER: f64 = 0.45;
const TREND_ER: f64 = 0.55;
const TREND_SLOPE_ATR: f64 = 0.75;
const ATR_STEP: f64 = 0.92;
const STEP_BOUNDS: (f64, f64) = (0.011, 0.036);
pub const STEP_RESET: f64 = 0.20;
pub const LEVELS: usize = 4;
const PRICE_DIGITS: u32 = 3;
const PRICE_STEP: f64 = 1. / 10_u32.pow(PRICE_DIGITS) as f64;
const TICK_EPSILON: f64 = 1e-9;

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
    pub bids: [Decimal; LEVELS],
    pub asks: [Decimal; LEVELS],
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
    if prices.len() != RANGE_BARS || hi < lo * (1. + step) || efficiency(prices) > RANGE_ER {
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
            let prior = history.iter().rev().take(CHANNEL_BARS);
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
        if self.prices.len() == RANGE_BARS {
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
            let mut prices = [p; DECAY_BARS + 1];
            for (i, b) in history.iter().rev().take(DECAY_BARS).enumerate() {
                prices[DECAY_BARS - 1 - i] = b.px();
            }
            if efficiency(&prices) <= DECAY_ER || (p - prices[0]) * f64::from(self.side) < 0. {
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
    let mut centers = [0.; SLOPE_HOURS + 1];
    let mut prices = [0.; BAND_HOURS];
    let mut prev = None;
    let mut n = 0;
    for h in hours.iter().filter(|h| h.time - HOUR_MS >= start) {
        let c = h.close;
        let last = prev.replace(c).unwrap_or(c);
        let tr = h.high.max(last) - h.low.min(last);
        const ALPHA: f64 = 2. / (EMA_HOURS + 1) as f64;
        ema = match n + 1 {
            EMA_HOURS => (ema + c) / EMA_HOURS as f64,
            count if count < EMA_HOURS => ema + c,
            _ => ALPHA.mul_add(c, (1. - ALPHA) * ema),
        };
        atr = match n + 1 {
            ATR_HOURS => (atr + tr) / ATR_HOURS as f64,
            count if count < ATR_HOURS => atr + tr,
            _ => ((ATR_HOURS - 1) as f64 * atr + tr) / ATR_HOURS as f64,
        };
        centers[n % centers.len()] = ema;
        total = total - prices[n % BAND_HOURS] + c;
        prices[n % BAND_HOURS] = c;
        n += 1;
        if n % BAND_RESUM_INTERVAL == 0 {
            total = (0..BAND_HOURS).map(|i| prices[(n + i) % BAND_HOURS]).sum();
        }
    }
    if n < BAND_HOURS {
        return Err(DataError::Warmup);
    }
    prices.rotate_left(n % BAND_HOURS);
    let mean = total / BAND_HOURS as f64;
    let sigma =
        (prices.iter().map(|p| (p - mean) * (p - mean)).sum::<f64>() / BAND_HOURS as f64).sqrt();
    let (lower, upper) = (mean - 2. * sigma, mean + 2. * sigma);
    let er = efficiency(&prices[BAND_HOURS - EFFICIENCY_HOURS - 1..]);
    let close = prices[BAND_HOURS - 1];
    let step = (ATR_STEP * atr / close)
        .max((upper - lower) / 2. / (4. * ema))
        .clamp(STEP_BOUNDS.0, STEP_BOUNDS.1);
    let slope = ema - centers[n % centers.len()];
    let direction = if er >= TREND_ER && slope.abs() >= TREND_SLOPE_ATR * atr {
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

fn levels(center: f64, step: f64) -> Result<([Decimal; LEVELS], [Decimal; LEVELS]), DataError> {
    let mut bids = [Decimal::ZERO; LEVELS];
    let mut asks = bids;
    for i in 0..LEVELS {
        let factor = (1. + step).powi(i as i32 + 1);
        bids[i] = Decimal::new(
            ((center / factor) / PRICE_STEP + TICK_EPSILON).floor() as i64,
            PRICE_DIGITS,
        );
        asks[i] = Decimal::new(
            ((center * factor) / PRICE_STEP - TICK_EPSILON).ceil() as i64,
            PRICE_DIGITS,
        );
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
                    (x.center / c - 1.).abs() >= s || (x.step / s - 1.).abs() >= STEP_RESET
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
            history: VecDeque::with_capacity(CHECKPOINT_BARS),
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
        if self.history.len() >= CHECKPOINT_BARS {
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
        if bytes.len() > 16384 || history.len() != CHECKPOINT_BARS {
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
        if now - last.close_ms > MAX_CHECKPOINT_AGE_MS {
            return Err(DataError::Gap);
        }
        Ok(model)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::candle::synthetic;

    #[test]
    fn restored_model_emits_the_same_next_decision_and_rejects_a_changed_prefix() {
        let mut rows = (0..CHECKPOINT_BARS as u64)
            .map(synthetic)
            .collect::<Vec<_>>();
        let mut m = Model::new("@107");
        for bar in &rows {
            m.push(bar.clone(), bar.close_ms()).unwrap();
        }
        let bytes = m.checkpoint().unwrap();
        let at = rows[WARMUP].close_ms();
        let mut restored = Model::restore("@107", &bytes, &rows, at).unwrap();
        let next = synthetic(CHECKPOINT_BARS as u64);
        assert_eq!(
            m.push(next.clone(), next.close_ms()),
            restored.push(next.clone(), next.close_ms())
        );
        assert_eq!(m.checkpoint().unwrap(), restored.checkpoint().unwrap());
        rows[2].trades += 1;
        assert_eq!(
            Model::restore("@107", &bytes, &rows, at),
            Err(DataError::Checkpoint)
        );
    }
}
