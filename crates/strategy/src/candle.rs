use crate::{BAR_INTERVAL, BAR_MS, HOUR_MS};
use rust_decimal::{Decimal, prelude::ToPrimitive};
use serde::{Deserialize, Serialize};

/// Exchange wire format. `T` is inclusive, `close_ms()` is exclusive.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candle {
    #[serde(rename = "s")]
    pub market: String,
    #[serde(rename = "i")]
    pub interval: String,
    #[serde(rename = "t")]
    pub start: i64,
    #[serde(rename = "T")]
    pub end: i64,
    #[serde(rename = "o")]
    pub open: Decimal,
    #[serde(rename = "h")]
    pub high: Decimal,
    #[serde(rename = "l")]
    pub low: Decimal,
    #[serde(rename = "c")]
    pub close: Decimal,
    #[serde(rename = "v")]
    pub volume: Decimal,
    #[serde(rename = "n")]
    pub trades: u64,
}

#[derive(Clone, Copy, Debug, thiserror::Error, PartialEq, Eq)]
pub enum DataError {
    #[error("wrong spot market or interval")]
    Market,
    #[error("misaligned or invalid candle time")]
    Time,
    #[error("forming candle")]
    Forming,
    #[error("invalid OHLCV or precision")]
    Price,
    #[error("non-contiguous or reordered candle")]
    Gap,
    #[error("conflicting duplicate")]
    Conflict,
    #[error("checkpoint version, state or history mismatch")]
    Checkpoint,
    #[error("insufficient history")]
    Warmup,
    #[error("invalid grid geometry")]
    Grid,
}

impl Candle {
    pub fn close_ms(&self) -> i64 {
        self.end.saturating_add(1)
    }

    pub fn validate(&self, market: &str, observed_ms: i64) -> Result<(), DataError> {
        self.validate_frame(market, (BAR_INTERVAL, BAR_MS), observed_ms)?;
        if [self.open, self.high, self.low, self.close]
            .iter()
            .any(|x| x.normalize().scale() > 3 || *x > Decimal::from(1_000_000_000u64))
        {
            return Err(DataError::Price);
        }
        Ok(())
    }

    /// Common wire invariants. The chart admits other periods and can discard
    /// one forming bar. Execution must use validate() for strict closed 30m data.
    pub fn validate_frame(
        &self,
        market: &str,
        (interval, width): (&str, i64),
        latest_close_ms: i64,
    ) -> Result<(), DataError> {
        if self.market != market || self.interval != interval {
            return Err(DataError::Market);
        }
        if width <= 0
            || self.start <= 0
            || self.start % width != 0
            || self.start.checked_add(width) != self.end.checked_add(1)
            || self.end == i64::MAX
        {
            return Err(DataError::Time);
        }
        if self.close_ms() > latest_close_ms {
            return Err(DataError::Forming);
        }
        if self.trades == 0
            || self.volume <= Decimal::ZERO
            || self.low <= Decimal::ZERO
            || self.low > self.open.min(self.close)
            || self.high < self.open.max(self.close)
        {
            return Err(DataError::Price);
        }
        Ok(())
    }
    pub(crate) fn px(&self) -> f64 {
        self.close.to_f64().expect("Decimal fits f64 range")
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
pub(crate) struct Hour {
    pub time: i64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
}

impl Hour {
    pub(crate) fn join(a: &Candle, b: &Candle) -> Result<Self, DataError> {
        if a.start % HOUR_MS != 0 || a.close_ms() != b.start || b.close_ms() % HOUR_MS != 0 {
            return Err(DataError::Gap);
        }
        Ok(Self {
            time: b.close_ms(),
            high: a.high.max(b.high).to_f64().ok_or(DataError::Price)?,
            low: a.low.min(b.low).to_f64().ok_or(DataError::Price)?,
            close: b.px(),
        })
    }
}

/// Repeatable synthetic scenario, never presented as observed market data.
/// Each bar has its own deterministic seed, so restart needs no RNG state.
pub fn synthetic(index: u64) -> Candle {
    use rust_decimal::Decimal as D;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_hour_closes_after_the_inclusive_wire_end() {
        let mut bar = synthetic(0);
        let close = bar.start + 30 * 60 * 1_000;
        assert_eq!(bar.interval, "30m");
        assert_eq!(bar.end, close - 1);
        assert_eq!(bar.validate("@107", bar.end), Err(DataError::Forming));
        assert_eq!(bar.validate("@107", close), Ok(()));
        bar.interval = "1h".into();
        assert_eq!(bar.validate("@107", close), Err(DataError::Market));
    }

    #[test]
    fn frame_validation_preserves_the_stricter_execution_contract() {
        let mut bar = synthetic(0);
        let close = bar.close_ms();
        let frame = (BAR_INTERVAL, BAR_MS);
        for width in [0, -1, i64::MAX] {
            assert_eq!(
                bar.validate_frame("@107", (BAR_INTERVAL, width), close),
                Err(DataError::Time)
            );
        }
        bar.high += Decimal::new(1, 4);
        assert_eq!(bar.validate_frame("@107", frame, close), Ok(()));
        assert_eq!(bar.validate("@107", close), Err(DataError::Price));
        bar.volume = Decimal::ZERO;
        assert_eq!(bar.validate("@107", close - 1), Err(DataError::Forming));
        assert_eq!(
            bar.validate_frame("@107", frame, close),
            Err(DataError::Price)
        );
        bar.end = i64::MAX;
        assert_eq!(
            bar.validate_frame("@107", frame, i64::MAX),
            Err(DataError::Time)
        );
    }
}
