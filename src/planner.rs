//! Plan against two independent worst cases. No sell proceeds finance a bid.
#![deny(clippy::float_arithmetic)]

use crate::{
    ledger::{Account, Available, Due, Ledger, MIN_ORDER, Order, Phase, Purpose, Risk},
    market::{Market, QuoteBounds, Side},
    signal::Signal,
};
use rust_decimal::{Decimal as D, RoundingStrategy, dec};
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

pub fn diff_orders<'a>(
    active: impl IntoIterator<Item = &'a Order>,
    mut targets: Vec<Due>,
) -> (Vec<Due>, Vec<&'a Order>) {
    let mut cancel = Vec::new();
    for o in active {
        if o.filled == D::ZERO
            && let Some(i) = targets.iter().position(|t| {
                t.side == o.side && t.price == o.price && t.qty == o.qty && t.purpose == o.purpose
            })
        {
            targets.remove(i);
        } else {
            cancel.push(o);
        }
    }
    (targets, cancel)
}

fn floor(v: D, scale: u32) -> D {
    v.trunc_with_scale(scale)
}
fn minimum(price: D, scale: u32) -> D {
    (MIN_ORDER / price).round_dp_with_strategy(scale, RoundingStrategy::ToPositiveInfinity)
}
fn minimum_buy(price: D, scale: u32, fee: D) -> D {
    let net = minimum(price, scale);
    if fee > D::ZERO && fee < D::ONE {
        (net / (D::ONE - fee)).round_dp_with_strategy(scale, RoundingStrategy::ToPositiveInfinity)
    } else {
        net
    }
}

// Each ask caps the cumulative size of all asks up to that price. Of at most
// 15 subsets, prefer the most levels, then the most usable FIFO inventory.
fn sell_grid(asks: &[(Due, D)], slots: usize, scale: u32) -> Vec<Due> {
    let mut best = Vec::new();
    let mut capacity = D::ZERO;
    for mask in 1_usize..1 << asks.len() {
        let count = mask.count_ones() as usize;
        if count > slots || count < best.len() {
            continue;
        }
        let mut total = D::ZERO;
        let mut rows = Vec::with_capacity(count);
        for (i, (row, limit)) in asks.iter().enumerate() {
            if mask & (1 << i) == 0 {
                continue;
            }
            total += row.qty;
            if total > *limit {
                break;
            }
            rows.push((row, *limit - total));
            if rows.len() == count && (count > best.len() || *limit > capacity) {
                capacity = *limit;
                best = rows;
                break;
            }
        }
    }
    // Split spare steps evenly without using a later level's minimum.
    let mut added = D::ZERO;
    let mut out = Vec::with_capacity(best.len());
    for (i, (row, _)) in best.iter().enumerate() {
        let share = best[i..]
            .iter()
            .enumerate()
            .map(|(j, (_, spare))| (*spare - added) / D::from(j + 1))
            .min()
            .unwrap_or_default();
        let extra = floor(share, scale);
        added += extra;
        out.push(Due {
            qty: row.qty + extra,
            ..**row
        });
    }
    out
}

impl Ledger {
    pub(crate) fn support_bid(
        &self,
        m: &Market,
        funds: &Available,
        mid: D,
    ) -> Result<Option<(D, D)>, Risk> {
        let Some((bids, step)) = self.support_grid else {
            return Ok(None);
        };
        if self.active().any(|o| o.side == Side::Buy) {
            return Ok(None);
        }
        let l = self.limits();
        let threshold = mid * (D::ONE - dec!(0.8) * step);
        let mut fallback = None;
        let mut nearest = None;
        for raw in bids {
            let price = m.price(Side::Buy, raw).map_err(|_| Risk::Quote)?;
            if price < l.lower
                || price > l.upper
                || price >= mid
                || self.active().any(|o| o.price == price)
            {
                continue;
            }
            let qty = minimum_buy(price, m.sz_decimals, l.fee);
            let cost = qty * price * (D::ONE + l.fee);
            if qty * self.hype_factor() > funds.room
                || cost > funds.cash + self.reserve() - funds.gap
            {
                continue;
            }
            if cost <= funds.cash {
                return Ok(None);
            }
            fallback.get_or_insert((price, qty));
            if price <= threshold {
                nearest = nearest.max(Some((price, qty)));
            }
        }
        Ok(nearest.or(fallback))
    }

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
        let factor = D::ONE + l.fee;
        let slots = |side| 4_usize.saturating_sub(self.active().filter(|o| o.side == side).count());
        let bids = slots(Side::Buy);
        for raw in s.bids {
            if result.len() == bids {
                break;
            }
            let price = m.price(Side::Buy, raw).map_err(|_| Risk::Quote)?;
            if price < l.lower || price > l.upper || price >= mid || !seen.insert(price) {
                continue;
            }
            let qty = minimum_buy(price, scale, l.fee);
            if qty > room {
                continue;
            }
            let cost = qty * price * factor;
            if cost <= cash {
                cash -= cost;
                room -= qty;
                result.push(Due {
                    side: Side::Buy,
                    price,
                    qty,
                    time: book.at,
                    purpose: Purpose::Grid,
                });
            }
        }
        let count = result.len();
        for (i, row) in result.iter_mut().enumerate() {
            let left = D::from(count - i);
            let unit = row.price * factor;
            let extra = floor((cash / left / unit).min(room / left), scale);
            cash -= extra * unit;
            room -= extra;
            row.qty += extra;
        }
        if result.is_empty()
            && let Some((price, qty)) = self.support_bid(m, &funds, mid)?
        {
            result.push(Due {
                side: Side::Buy,
                price,
                qty,
                time: book.at,
                purpose: Purpose::Support,
            });
        }

        let mut levels = s.asks;
        levels.sort_unstable();
        let mut lots = self.free_lots().peekable();
        let mut cleared = D::ZERO;
        let mut asks = Vec::with_capacity(4);
        for raw in levels {
            let price = m.price(Side::Sell, raw).map_err(|_| Risk::Quote)?;
            if price < l.lower
                || price > l.upper
                || price <= mid.max(s.close)
                || !seen.insert(price)
            {
                continue;
            }
            while let Some((_, qty)) = lots.next_if(|(lot, _)| price >= lot.floor(l)) {
                cleared += qty;
            }
            let limit = floor(cleared.min(funds.hype) / hype_factor, scale);
            let qty = minimum(price, scale);
            if qty <= limit {
                asks.push((
                    Due {
                        side: Side::Sell,
                        price,
                        qty,
                        time: book.at,
                        purpose: Purpose::Grid,
                    },
                    limit,
                ));
            }
        }
        result.extend(sell_grid(&asks, slots(Side::Sell), scale));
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
