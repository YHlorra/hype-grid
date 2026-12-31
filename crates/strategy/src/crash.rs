//! Independent intraday guard. Price observations cannot release their own lock.
use crate::{
    HOUR_MS,
    candle::{DataError, Hour},
};
use rust_decimal::{Decimal, prelude::ToPrimitive};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

const LONG_HOURS: usize = 168;
const SHORT_HOURS: usize = 14;
const RSI_PERIOD: usize = 14;
const HISTORY: usize = LONG_HOURS + 1;
const EMA9_ALPHA: f64 = 2. / 10.;
const EMA21_ALPHA: f64 = 2. / 22.;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Trigger {
    CrashProtect,
    ExtremeDip,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Readout {
    pub trigger: Option<Trigger>,
    pub drop_1h: f64,
    pub drop_3h: f64,
    pub effective_atr: f64,
    pub crash_1h: f64,
    pub crash_3h: f64,
    pub extreme: f64,
    pub rsi: f64,
}

/// Computed only when a full hour closes. Hot book path is constant time.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CrashReference {
    pub through: i64,
    last: f64,
    third: f64,
    short: f64,
    long: f64,
    ema9: f64,
    ema21: f64,
    gained: f64,
    lost: f64,
}

impl CrashReference {
    pub(crate) fn from_hours(hours: &VecDeque<Hour>) -> Result<Self, DataError> {
        if hours.len() < HISTORY {
            return Err(DataError::Warmup);
        }
        let h = hours
            .range(hours.len() - HISTORY..)
            .copied()
            .collect::<Vec<_>>();
        let mut s = Self {
            through: h[HISTORY - 1].time,
            last: h[HISTORY - 1].close,
            third: h[HISTORY - 3].close,
            short: 0.,
            long: 0.,
            ema9: h[0].close,
            ema21: h[0].close,
            gained: 0.,
            lost: 0.,
        };
        for i in 1..HISTORY {
            let bar = h[i];
            let prev = h[i - 1];
            if bar.time - prev.time != HOUR_MS {
                return Err(DataError::Gap);
            }
            let tr = (bar.high - bar.low)
                .max((bar.high - prev.close).abs())
                .max((bar.low - prev.close).abs());
            s.long += tr;
            if i > LONG_HOURS - SHORT_HOURS {
                s.short += tr;
            }
            s.ema9 += (bar.close - s.ema9) * EMA9_ALPHA;
            s.ema21 += (bar.close - s.ema21) * EMA21_ALPHA;
            // The current midpoint supplies the last RSI change.
            if i > HISTORY - RSI_PERIOD {
                s.gained += (bar.close - prev.close).max(0.);
                s.lost += (prev.close - bar.close).max(0.);
            }
        }
        s.short /= SHORT_HOURS as f64;
        s.long /= LONG_HOURS as f64;
        Ok(s)
    }
    pub fn evaluate(&self, mid: Decimal, at: i64) -> Result<Readout, DataError> {
        if at < self.through || at - self.through >= HOUR_MS {
            return Err(DataError::Gap);
        }
        let mid = mid.to_f64().filter(|p| *p > 0.).ok_or(DataError::Price)?;
        let effective_atr =
            (0.6 * (self.short / mid * 100.) + 0.4 * (self.long / mid * 100.)).clamp(0.75, 4.5);
        let crash_1h = -(effective_atr * 1.85).clamp(2.2, 4.8);
        let crash_3h = -(effective_atr * 3.1).clamp(3.8, 8.2);
        let extreme = -(effective_atr * 4.8).clamp(6.8, 13.);
        let drop_1h = (mid - self.last) / self.last * 100.;
        let drop_3h = (mid - self.third) / self.third * 100.;
        let gain = self.gained + (mid - self.last).max(0.);
        let loss = self.lost + (self.last - mid).max(0.);
        let rsi = if gain + loss == 0. {
            50.
        } else {
            (100. * gain / (gain + loss) * 100.).round() / 100.
        };
        let ema9 = self.ema9 + (mid - self.ema9) * EMA9_ALPHA;
        let ema21 = self.ema21 + (mid - self.ema21) * EMA21_ALPHA;
        let trigger = if drop_1h <= extreme || drop_3h <= extreme * 1.15 {
            Some(Trigger::ExtremeDip)
        } else if drop_1h <= crash_1h
            || (drop_1h < -0.25 && (drop_3h <= crash_3h || (ema9 < ema21 * 0.985 && rsi < 33.)))
        {
            Some(Trigger::CrashProtect)
        } else {
            None
        };
        Ok(Readout {
            trigger,
            drop_1h,
            drop_3h,
            effective_atr,
            crash_1h,
            crash_3h,
            extreme,
            rsi,
        })
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Circuit {
    pub active: Option<Trigger>,
    triggered_at: i64,
    permitted_close: Option<i64>,
    last_book: i64,
}
impl Circuit {
    /// A close is judged against the 169 hours *before* it, never itself.
    pub fn closed(
        &mut self,
        prior: &CrashReference,
        close: Decimal,
        at: i64,
    ) -> Result<(), DataError> {
        if prior.through.checked_add(HOUR_MS) != Some(at) {
            return Err(DataError::Gap);
        }
        let verdict = prior.evaluate(close, at - 1)?;
        if let Some(trigger) = verdict.trigger {
            self.trip(trigger, at);
        } else if self.active.is_some() && prior.through >= self.triggered_at {
            self.permitted_close = Some(at);
        }
        Ok(())
    }
    fn trip(&mut self, reason: Trigger, at: i64) {
        self.active = Some(reason);
        self.triggered_at = self.triggered_at.max(at);
        self.permitted_close = None;
    }
    pub fn book(
        &mut self,
        reference: &CrashReference,
        mid: Decimal,
        at: i64,
        reconciled: bool,
    ) -> Result<Readout, DataError> {
        if at < self.last_book {
            return Err(DataError::Time);
        }
        let result = reference.evaluate(mid, at)?;
        self.last_book = at;
        if let Some(trigger) = result.trigger {
            self.trip(trigger, at);
        } else if reconciled
            && self.permitted_close == Some(reference.through)
            && at > self.triggered_at
        {
            self.active = None;
            self.permitted_close = None;
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::dec;
    #[test]
    fn requires_full_subsequent_hour_fresh_book_and_reconciliation() {
        let mut hours = (1..=169)
            .map(|i| Hour {
                time: i * HOUR_MS,
                high: 100.1,
                low: 99.9,
                close: 100.,
            })
            .collect::<VecDeque<_>>();
        let mut reference = CrashReference::from_hours(&hours).unwrap();
        let t = reference.through;
        assert_eq!(reference.evaluate(dec!(100), t).unwrap().rsi, 50.);
        assert_eq!(
            reference.evaluate(dec!(97), t).unwrap().trigger,
            Some(Trigger::CrashProtect)
        );
        assert_eq!(
            reference.evaluate(dec!(92), t).unwrap().trigger,
            Some(Trigger::ExtremeDip)
        );
        assert!(reference.evaluate(dec!(100), t + HOUR_MS).is_err());
        let mut circuit = Circuit::default();
        circuit.book(&reference, dec!(90), t + 1, true).unwrap();
        for i in 1..=2 {
            let time = t + i * HOUR_MS;
            circuit.closed(&reference, dec!(100), time).unwrap();
            hours.push_back(Hour { time, ..hours[0] });
            reference = CrashReference::from_hours(&hours).unwrap();
            circuit.book(&reference, dec!(100), time, i == 1).unwrap();
            assert!(circuit.active.is_some());
        }
        circuit
            .book(&reference, dec!(100), reference.through + 1, true)
            .unwrap();
        assert!(circuit.active.is_none());
        assert!(circuit.book(&reference, dec!(100), t, true).is_err());
    }
}
