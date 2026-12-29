//! Plan against two independent worst cases. No sell proceeds finance a bid.
#![deny(clippy::float_arithmetic)]

use crate::{
    ledger::{Account, Due, Ledger, MIN_ORDER, Order, Phase, Purpose, Risk},
    market::{Market, QuoteBounds, Side},
    signal::Signal,
};
use rust_decimal::{Decimal as D, RoundingStrategy};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug)]
pub struct Book {
    pub bid: D,
    pub ask: D,
    pub at: i64,
}
impl Book {
    pub fn bounds(self, l: &Ledger) -> QuoteBounds {
        QuoteBounds {
            best_bid: self.bid,
            best_ask: self.ask,
            min_price: l.limits().lower,
            max_price: l.limits().upper,
        }
    }
    pub fn mid(self) -> Result<D, Risk> {
        if self.bid <= D::ZERO || self.ask <= self.bid || self.ask > D::from(1_000_000_000u64) {
            return Err(Risk::Quote);
        }
        Ok((self.bid + self.ask) / D::TWO)
    }
}

pub fn should_cancel(o: &Order, direction: i8, crash: bool, reset: bool) -> bool {
    o.phase == Phase::Open
        && ((o.side == Side::Buy && (crash || direction < 0))
            || (o.side == Side::Sell && direction > 0)
            || (reset && direction == 0 && !crash))
}

fn floor(v: D, scale: u32) -> D {
    v.trunc_with_scale(scale)
}
fn minimum(price: D, scale: u32) -> D {
    (MIN_ORDER / price).round_dp_with_strategy(scale, RoundingStrategy::ToPositiveInfinity)
}

impl Ledger {
    pub fn grid(&self, m: &Market, a: &Account, book: Book, s: &Signal) -> Result<Vec<Due>, Risk> {
        if s.close_ms != self.last_close()
            || s.market != m.coin
            || book.at < s.close_ms
            || book.at - s.close_ms >= crate::BAR_MS
        {
            return Err(Risk::Stale);
        }
        if self.direction() != 0 || self.halted() || !s.established {
            return Err(Risk::Protected);
        }
        if self.active().any(Order::pending) {
            return Err(Risk::Uncertain);
        }
        let mid = book.mid()?;
        let funds = self.available(a)?;
        let l = self.limits();
        let mut seen = self.active().map(|o| o.price).collect::<BTreeSet<_>>();
        let mut result = Vec::with_capacity(8);
        let scale = m.sz_decimals;
        let hype_factor = self.hype_factor();
        let mut room = funds.room / hype_factor;
        let mut cash = funds.cash;
        let mut sell = funds.hype / hype_factor;
        let factor = D::ONE + l.fee;
        // A common floor guarantees every allocated fragment can clear its own cost.
        let cost_floor = self
            .lots()
            .iter()
            .map(|lot| lot.floor(l))
            .max()
            .unwrap_or_default();
        for (side, levels) in [(Side::Buy, s.bids), (Side::Sell, s.asks)] {
            let mut slots =
                4_usize.saturating_sub(self.active().filter(|o| o.side == side).count());
            let first = result.len();
            for raw in levels {
                if slots == 0 {
                    break;
                }
                let px = m.price(side, raw).map_err(|_| Risk::Quote)?;
                if px < l.lower || px > l.upper || !seen.insert(px) {
                    continue;
                }
                let qty = minimum(px, scale);
                match side {
                    Side::Buy if px < mid && qty <= room && qty * px * factor <= cash => {
                        cash -= qty * px * factor;
                        room -= qty;
                    }
                    Side::Sell if px > mid.max(s.close) && px >= cost_floor && qty <= sell => {
                        sell -= qty;
                    }
                    _ => continue,
                }
                slots -= 1;
                result.push(Due {
                    side,
                    price: px,
                    qty,
                    time: book.at,
                    purpose: Purpose::Grid,
                });
            }
            let total = result.len();
            for (i, row) in result.iter_mut().enumerate().skip(first) {
                let count = D::from(total - i);
                let extra = match side {
                    Side::Buy => {
                        let unit = row.price * factor;
                        let q = floor((cash / count / unit).min(room / count), scale);
                        cash -= q * unit;
                        room -= q;
                        q
                    }
                    Side::Sell => {
                        let q = floor(sell / count, scale);
                        sell -= q;
                        q
                    }
                };
                row.qty += extra;
            }
        }
        Ok(result)
    }
    /// Combine sub-lot obligations only when all contributors predate the
    /// close. Consume only the rounded quantity, leaving dust attributable.
    pub fn prepare_pair(
        &mut self,
        m: &Market,
        a: &Account,
        book: Book,
        s: &Signal,
        side: Side,
    ) -> Result<Option<String>, Risk> {
        if s.market != m.coin
            || s.close_ms != self.last_close()
            || !s.established
            || s.rebuild
            || self.halted()
            || self.direction() != 0
        {
            return Ok(None);
        }
        let mid = book.mid()?;
        let mut qty = D::ZERO;
        let mut limit = if side == Side::Buy {
            book.bid.min(s.close - D::new(1, 3))
        } else {
            book.ask.max(s.close + D::new(1, 3))
        };
        for d in self
            .due
            .iter()
            .filter(|d| d.side == side && d.time < s.close_ms)
        {
            qty += d.qty;
            limit = match side {
                Side::Buy => limit.min(d.price),
                Side::Sell => limit.max(d.price),
            };
        }
        if qty == D::ZERO || limit <= D::ZERO {
            return Ok(None);
        }
        let funds = self.available(a)?;
        if side == Side::Sell
            && let Some(floor) = self.lots().iter().map(|l| l.floor(self.limits())).max()
        {
            limit = limit.max(floor);
        }
        let price = m.price(side, limit).map_err(|_| Risk::Quote)?;
        let capacity = match side {
            Side::Buy => (funds.room / self.hype_factor())
                .min(funds.cash / price / (D::ONE + self.limits().fee)),
            Side::Sell => funds.hype / self.hype_factor(),
        };
        let qty = floor(qty.min(capacity), m.sz_decimals);
        if qty * price < MIN_ORDER
            || price < self.limits().lower
            || price > self.limits().upper
            || self.active().any(|o| o.price == price)
            || self.active().filter(|o| o.side == side).count() >= 4
            || (side == Side::Buy && price >= mid)
            || (side == Side::Sell && price <= mid)
        {
            return Ok(None);
        }
        let id = self.prepare(
            m,
            a,
            book.bounds(self),
            Due {
                side,
                qty,
                price,
                time: book.at,
                purpose: Purpose::Pair,
            },
        )?;
        let mut left = qty;
        for due in self
            .due
            .iter_mut()
            .filter(|d| d.side == side && d.time < s.close_ms)
        {
            let take = due.qty.min(left);
            due.qty -= take;
            left -= take;
        }
        self.due.retain(|d| d.qty > D::ZERO);
        Ok(Some(id))
    }
}
