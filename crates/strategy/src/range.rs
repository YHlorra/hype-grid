//! V3 range and vacancy. Input bars have already passed feed continuity checks.
use crate::{BAR_MS, candle::Candle};
use rust_decimal::{Decimal as D, MathematicalOps, dec};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RangeError {
    #[error("missing closed candles")]
    Stale,
    #[error("invalid channel state or price")]
    Facts,
    #[error("unrepresentable grid ratio")]
    Quote,
}

pub const RADIUS: i8 = 4;
pub const LEVEL_COUNT: usize = RADIUS as usize * 2;
pub const WINDOW: usize = 336;
const CONFIRM: usize = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RangeState {
    center: D,
    ratio: D,
    built: i64,
    hole: i8,
    last_fill: Option<(i64, u64, u64)>,
}
impl RangeState {
    pub fn built(&self) -> i64 {
        self.built
    }
    fn raw(&self, level: i8) -> D {
        let factor = (0..level.unsigned_abs()).fold(D::ONE, |x, _| x * self.ratio);
        if level < 0 {
            self.center / factor
        } else {
            self.center * factor
        }
    }
    pub fn valid(&self, at: i64) -> bool {
        self.built > 0
            && self.built <= at
            && self.built % BAR_MS == 0
            && (-RADIUS..=RADIUS).contains(&self.hole)
            && (dec!(1.006)..=dec!(1.020)).contains(&self.ratio)
            && self.center > D::ZERO
            && self.center <= dec!(1000000000)
    }
    pub fn build(history: &[Candle]) -> Result<Self, RangeError> {
        let bars = history.last_chunk::<WINDOW>().ok_or(RangeError::Stale)?;
        let last = &bars[WINDOW - 1];
        Self::from_channel(last, bars.iter().map(|b| (b.low, b.high)), None)
    }

    /// The research Envelope estimator, using only closed candles. Rebuild
    /// the hourly indicators from the same trailing 685 bars as the reference.
    pub fn continuous(history: &[Candle]) -> Result<Self, RangeError> {
        let bars = history
            .last_chunk::<{ crate::WARMUP + 1 }>()
            .ok_or(RangeError::Stale)?;
        validate_window(bars)?;
        let last = bars.last().ok_or(RangeError::Stale)?;
        let mut model = crate::signal::Model::new(&last.market);
        for b in bars {
            model
                .push(b.clone(), b.close_ms())
                .map_err(|_| RangeError::Facts)?;
        }
        let signal = model.signal().ok_or(RangeError::Stale)?;
        let center = D::try_from(signal.candidate_center).map_err(|_| RangeError::Quote)?;
        let candidate_step = D::try_from(signal.candidate_step).map_err(|_| RangeError::Quote)?;
        let mut closes = bars[bars.len() - WINDOW..]
            .iter()
            .map(|b| b.close)
            .collect::<Vec<_>>();
        closes.sort_unstable();
        let k = WINDOW / 20;
        let (low, high) = (closes[k], closes[WINDOW - 1 - k]);
        let mid = (high + low) / D::TWO;
        let trim = Self::from_span(last, mid, high / mid)?;
        let ratio = D::ONE + candidate_step.max(trim.step());
        Self::from_span(last, center, ratio.powi(4))
    }

    /// A caller may supply a separate estimate of the center. Width, price
    /// clamps, grid radius and vacancy selection are shared across estimators.
    pub fn from_channel(
        last: &Candle,
        bounds: impl Iterator<Item = (D, D)>,
        anchor: Option<D>,
    ) -> Result<Self, RangeError> {
        let (low, high) = bounds
            .reduce(|(lo, hi), (l, h)| (lo.min(l), hi.max(h)))
            .ok_or(RangeError::Stale)?;
        if last.close <= D::ZERO || low <= D::ZERO || high < low || high > dec!(1000000000) {
            return Err(RangeError::Facts);
        }
        let mid = (high + low) / D::TWO;
        Self::from_span(last, anchor.unwrap_or(mid), high / mid)
    }

    /// Build a geometric grid from its proposed center and upper/center ratio.
    pub fn from_span(last: &Candle, anchor: D, span: D) -> Result<Self, RangeError> {
        if last.close <= D::ZERO
            || last.close > dec!(1000000000)
            || anchor <= D::ZERO
            || span < D::ONE
        {
            return Err(RangeError::Facts);
        }
        let ratio = span
            .sqrt()
            .and_then(|v| v.sqrt())
            .ok_or(RangeError::Quote)?
            .clamp(dec!(1.006), dec!(1.020));
        let center = anchor.clamp(last.close / ratio, last.close * ratio);
        let mut grid = Self {
            center,
            ratio,
            built: last.close_ms(),
            hole: 0,
            last_fill: None,
        };
        grid.hole = (-1..=1)
            .min_by_key(|&n| (grid.raw(n) - last.close).abs())
            .ok_or(RangeError::Quote)?;
        Ok(grid)
    }
    pub fn needs_rebuild<'a>(
        &self,
        history: impl DoubleEndedIterator<Item = &'a Candle> + ExactSizeIterator + Clone,
    ) -> Result<bool, RangeError> {
        if history.len() < CONFIRM {
            return Err(RangeError::Stale);
        }
        // Only borrow the latest confirmation window. The full channel is
        // recalculated on a confirmed breakout, never on an ordinary close.
        let mut tail = history.clone().rev();
        let last = tail.next().ok_or(RangeError::Stale)?;
        let prior = tail.next().ok_or(RangeError::Stale)?;
        let at = last.close_ms();
        if !self.valid(at) {
            return Err(RangeError::Facts);
        }
        if at - self.built < BAR_MS * CONFIRM as i64 {
            return Ok(false);
        }
        let avg = history.rev().take(CONFIRM).map(|b| b.close).sum::<D>() / D::from(CONFIRM);
        let lo = self.raw(-RADIUS);
        let hi = self.raw(RADIUS);
        let recent = [avg, last.close, prior.close];
        Ok(recent.iter().all(|p| *p >= hi) || recent.iter().all(|p| *p <= lo))
    }
    pub fn update<'a>(
        &mut self,
        history: impl DoubleEndedIterator<Item = &'a Candle> + ExactSizeIterator + Clone,
    ) -> Result<bool, RangeError> {
        if self.needs_rebuild(history.clone())? {
            let window = history
                .rev()
                .take(WINDOW)
                .rev()
                .cloned()
                .collect::<Vec<_>>();
            *self = Self::build(&window)?;
            return Ok(true);
        }
        Ok(false)
    }

    pub fn center(&self) -> D {
        self.center
    }
    pub fn step(&self) -> D {
        self.ratio - D::ONE
    }
    pub fn vacancy(&self) -> i8 {
        self.hole
    }
    pub fn levels(&self) -> impl Iterator<Item = i8> {
        (-RADIUS..self.hole).rev().chain(self.hole + 1..=RADIUS)
    }
    pub fn price(&self, level: i8) -> Option<D> {
        (-RADIUS..=RADIUS).contains(&level).then(|| self.raw(level))
    }
    /// Accept only the newest execution from this range generation.
    pub fn observe_fill(&mut self, built: i64, level: i8, key: (i64, u64, u64)) {
        if built == self.built
            && (-RADIUS..=RADIUS).contains(&level)
            && self.last_fill.is_none_or(|old| key > old)
        {
            self.hole = level;
            self.last_fill = Some(key);
        }
    }
}
fn validate_window(bars: &[Candle]) -> Result<(), RangeError> {
    let last = bars.last().ok_or(RangeError::Stale)?;
    for b in bars {
        b.validate(&last.market, last.close_ms())
            .map_err(|_| RangeError::Facts)?;
    }
    if bars.windows(2).any(|w| w[0].close_ms() != w[1].start) {
        return Err(RangeError::Facts);
    }
    Ok(())
}

/// Confirm rising travel and a new high over the preceding seven days.
/// Once active, retain protection only while the close exceeds the six-hour mean.
pub fn breakout(history: &[Candle], step: D, was_rally: bool) -> Result<bool, RangeError> {
    let bars = history
        .last_chunk::<{ WINDOW + 1 }>()
        .ok_or(RangeError::Stale)?;
    if !(dec!(0.006)..=dec!(0.020)).contains(&step) {
        return Err(RangeError::Facts);
    }
    validate_window(bars)?;
    let tail = bars.last_chunk::<13>().ok_or(RangeError::Stale)?;
    let last = tail[12].close;
    let mean = tail[1..].iter().map(|b| b.close).sum::<D>() / D::from(12);
    if last <= mean || was_rally {
        return Ok(last > mean);
    }
    let travel = tail
        .windows(2)
        .map(|w| (w[1].close - w[0].close).abs())
        .sum::<D>();
    let net = last - tail[0].close;
    let day = bars[bars.len() - 49].close;
    let rising = net > D::ZERO
        && net * D::from(3) >= travel * D::TWO
        && last >= day.min(tail[0].close) * (D::ONE + step);
    Ok(rising && bars[..WINDOW].iter().all(|b| last > b.close))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::candle::synthetic;
    #[test]
    fn two_closes_and_mean_must_agree_with_cooldown() {
        let mut bars = (0..350).map(synthetic).collect::<Vec<_>>();
        for b in &mut bars {
            b.high = dec!(66);
            b.low = dec!(64);
            b.close = dec!(65);
            b.open = dec!(65);
        }
        let mut g = RangeState::build(&bars[..336]).unwrap();
        for b in &mut bars[346..] {
            b.high = dec!(70);
            b.close = dec!(70);
        }
        assert!(!g.update(bars[..348].iter()).unwrap());
        assert!(g.update(bars[..350].iter()).unwrap());
        assert!(!g.update(bars[..350].iter()).unwrap());
        assert_eq!(g.built, bars[349].close_ms());
    }

    #[test]
    fn range_requires_full_history_and_quotes_only_its_own_levels() {
        let bars = (0..WINDOW as u64).map(synthetic).collect::<Vec<_>>();
        assert_eq!(RangeState::build(&bars[1..]), Err(RangeError::Stale));
        let grid = RangeState::build(&bars).unwrap();
        assert_eq!(grid.price(0), Some(grid.center()));
        assert_eq!(grid.price(-RADIUS - 1), None);
        assert_eq!(grid.price(RADIUS + 1), None);
        assert_eq!(grid.levels().count(), LEVEL_COUNT);
        assert!(grid.levels().all(|i| i != grid.vacancy()));
    }

    #[test]
    fn vacancy_survives_replay_and_rejects_old_fills() {
        let bars = (0..WINDOW as u64).map(synthetic).collect::<Vec<_>>();
        let mut grid = RangeState::build(&bars).unwrap();
        grid.observe_fill(grid.built, 2, (31, 1, 2));
        let mut copy: RangeState =
            serde_json::from_slice(&serde_json::to_vec(&grid).unwrap()).unwrap();
        copy.observe_fill(grid.built - 1, -3, (32, 2, 1));
        copy.observe_fill(grid.built, -1, (31, 1, 2));
        assert_eq!(copy, grid);
        assert_eq!(
            copy.levels().collect::<Vec<_>>(),
            [1, 0, -1, -2, -3, -4, 3, 4]
        );
    }
    fn flat(n: usize) -> Vec<Candle> {
        (0..n)
            .map(|i| {
                let mut b = synthetic(i as u64);
                b.open = dec!(65);
                b.close = dec!(65);
                b.low = dec!(64);
                b.high = dec!(66);
                b
            })
            .collect()
    }

    #[test]
    fn continuous_matches_the_original_envelope_estimator() {
        let bars = (0..720).map(synthetic).collect::<Vec<_>>();
        for end in [685, 686, 697, 720] {
            let input = &bars[..end];
            let last = input.last().unwrap();
            let mut model = crate::signal::Model::new(&last.market);
            for b in &input[end - 685..] {
                model.push(b.clone(), b.close_ms()).unwrap();
            }
            let signal = model.signal().unwrap();
            let mut closes = input[end - WINDOW..]
                .iter()
                .map(|b| b.close)
                .collect::<Vec<_>>();
            closes.sort_unstable();
            let k = WINDOW / 20;
            let trim = RangeState::from_channel(
                last,
                std::iter::once((closes[k], closes[WINDOW - 1 - k])),
                None,
            )
            .unwrap();
            let ratio = D::ONE + D::try_from(signal.candidate_step).unwrap().max(trim.step());
            let expected = RangeState::from_span(
                last,
                D::try_from(signal.candidate_center).unwrap(),
                ratio.powi(4),
            )
            .unwrap();
            assert_eq!(RangeState::continuous(input).unwrap(), expected);
        }
        assert_eq!(RangeState::continuous(&bars[..684]), Err(RangeError::Stale));
        let mut gap = bars[..685].to_vec();
        gap[20].start += BAR_MS;
        assert_eq!(RangeState::continuous(&gap), Err(RangeError::Facts));
        let mut bad = bars[..685].to_vec();
        bad[400].close = D::ZERO;
        assert_eq!(RangeState::continuous(&bad), Err(RangeError::Facts));
    }

    #[test]
    fn breakout_excludes_trigger_and_preserves_the_active_mean_exit() {
        let mut bars = flat(WINDOW + 1);
        assert_eq!(
            breakout(&bars[..WINDOW], dec!(0.01), false),
            Err(RangeError::Stale)
        );
        assert_eq!(breakout(&bars, D::ZERO, false), Err(RangeError::Facts));
        assert!(!breakout(&bars, dec!(0.01), false).unwrap());
        let last = bars.last_mut().unwrap();
        last.close = dec!(67);
        last.high = dec!(68);
        assert!(breakout(&bars, dec!(0.01), false).unwrap());
        bars[0].close = dec!(67);
        bars[0].high = dec!(68);
        assert!(!breakout(&bars, dec!(0.01), false).unwrap());
        assert!(breakout(&bars, dec!(0.01), true).unwrap());
        bars.last_mut().unwrap().close = dec!(65);
        assert!(!breakout(&bars, dec!(0.01), true).unwrap());
        bars[10].start += BAR_MS;
        assert_eq!(breakout(&bars, dec!(0.01), true), Err(RangeError::Facts));
    }
}
