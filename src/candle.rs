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
        if self.market != market || self.interval != BAR_INTERVAL {
            return Err(DataError::Market);
        }
        if self.start <= 0
            || self.start % BAR_MS != 0
            || self.start.checked_add(BAR_MS) != self.end.checked_add(1)
            || self.end == i64::MAX
        {
            return Err(DataError::Time);
        }
        if self.close_ms() > observed_ms {
            return Err(DataError::Forming);
        }
        if self.trades == 0
            || self.volume <= Decimal::ZERO
            || self.low <= Decimal::ZERO
            || self.low > self.open.min(self.close)
            || self.high < self.open.max(self.close)
            || [self.open, self.high, self.low, self.close]
                .iter()
                .any(|x| x.normalize().scale() > 3 || *x > Decimal::from(1_000_000_000u64))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::simulation::synthetic;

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
}
