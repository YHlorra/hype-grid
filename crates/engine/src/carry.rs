//! Carry sizing shared by the offline replay and the live ledger.
//! Monetary reservations are part of cash until a confirmed execution.
use crate::{
    ledger::{Limits, QuotePurpose as Purpose, Risk, Target as Due},
    market::{MIN_ORDER, Side, round_price},
};
use grid_strategy::range::{RADIUS, RangeState};
use rust_decimal::{Decimal as D, MathematicalOps, RoundingStrategy, dec};
use serde::{Deserialize, Serialize};

pub const VERSION: &str = "carry-v3/7d-6h/1";
pub const WEIGHTS: [D; 4] = [dec!(0.30), dec!(0.20), dec!(0.20), dec!(0.30)];

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Bids {
    Anchored,
    Flexible,
    Continuous,
    Ladder,
}

/// Replaceable quote settings only. No signer, ledger or risk limits.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub bids: Bids,
    pub levels: u8,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            bids: Bids::Anchored,
            levels: WEIGHTS.len() as u8,
        }
    }
}

impl Policy {
    pub fn validate(self) -> Result<(), Risk> {
        if !(1..=WEIGHTS.len()).contains(&usize::from(self.levels)) {
            return Err(Risk::Limits);
        }
        Ok(())
    }

    // The smallest four-way slice must buy one ticket. A two-ticket
    // activation floor alone cannot cover a whole ladder.
    fn ladder_budget(l: &Limits) -> D {
        ticket(l) / WEIGHTS.into_iter().min().unwrap()
    }

    // The original anchor is opening ordinary cash above the two-ticket
    // floor. When that floor does not bind, cash is already > 16 tickets.
    pub(crate) fn small(l: &Limits, anchor: D) -> bool {
        anchor + D::TWO * ticket(l) <= Self::ladder_budget(l)
    }

    pub fn parked(self, l: &Limits, anchor: D) -> D {
        if self.bids != Bids::Anchored && Self::small(l, anchor) {
            D::ZERO
        } else {
            anchor
        }
    }

    fn bid_pool(self, l: &Limits, slots: D, depth: usize, unit: D) -> D {
        let anchored = slots * unit;
        match self.bids {
            Bids::Anchored | Bids::Flexible | Bids::Continuous => anchored,
            Bids::Ladder => {
                anchored.max(Self::ladder_budget(l) * D::from(depth) / D::from(WEIGHTS.len()))
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Capital {
    pub parked: D,
    pub held: D,
    pub upper: D,
    pub unit: D,
}

pub fn ticket(l: &Limits) -> D {
    (MIN_ORDER + dec!(0.01) * l.upper) * (D::ONE + l.fee)
}
fn ceil(q: D) -> D {
    q.round_dp_with_strategy(2, RoundingStrategy::ToPositiveInfinity)
}

impl Capital {
    pub fn opening_parked(l: &Limits, ordinary: D, tradable: D, mark: D, share: D) -> D {
        let cap = (ordinary * share)
            .min(tradable * mark / D::TWO)
            .max(D::TWO * ticket(l));
        (ordinary - cap).max(D::ZERO)
    }

    /// Recompute the protected envelope from current balances. Only the target
    /// unit is retained across fills until the next range rebuild.
    #[allow(clippy::too_many_arguments)]
    pub fn continuous(
        self,
        limits: &Limits,
        cash: D,
        hype: D,
        funded: D,
        center: D,
        rally: bool,
        reset_unit: bool,
    ) -> Result<Self, Risk> {
        limits.validate()?;
        if funded < D::ZERO
            || funded > limits.reserve
            || cash < self.parked + funded
            || self.parked < D::ZERO
            || self.unit < D::ZERO
            || hype < limits.base
            || hype > limits.maximum
            || center <= D::ZERO
            || center > dec!(1000000000)
        {
            return Err(Risk::Funds);
        }
        let excess = hype - limits.base;
        let cash_value = (cash - self.parked - funded) / center;
        let held = if rally {
            ((D::from(3) * excess + cash_value) / D::from(4)).min(excess)
        } else {
            excess / D::TWO
        };
        let upper = (excess / D::TWO).max(held);
        let unit = if reset_unit {
            (excess - held) / (D::ONE + limits.fee) / D::from(4)
        } else {
            self.unit
        };
        Ok(Self {
            parked: self.parked,
            held,
            upper,
            unit,
        })
    }

    pub fn open(l: &Limits, cash: D, hype: D, funded: D, mark: D) -> Result<Self, Risk> {
        l.validate()?;
        if cash < funded
            || hype < l.base
            || hype > l.maximum
            || funded < D::ZERO
            || funded > l.reserve
            || mark <= D::ZERO
            || mark > dec!(1000000000)
        {
            return Err(Risk::Funds);
        }
        let ordinary = cash - funded;
        let tradable = hype - l.base;
        Ok(Self {
            parked: Self::opening_parked(l, ordinary, tradable, mark, dec!(0.125)),
            held: tradable * dec!(0.25),
            upper: tradable / D::TWO,
            unit: tradable / D::TEN,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct State {
    // Until old orders have terminal evidence, the old strategy still owns
    // all reservations. Opening amounts are sampled only after reconciliation.
    pub capital: Option<Capital>,
    #[serde(default)]
    pub policy: Policy,
    pub funded: D,
    pub shifted_up: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rally: bool,
    #[serde(skip)]
    pub allow_dip: bool,
    #[serde(skip)]
    pub approved: Vec<Due>,
}

pub struct Plan<'a> {
    pub policy: Policy,
    pub limits: &'a Limits,
    pub grid: &'a RangeState,
    pub hole: i8,
    pub at: i64,
    pub mark: D,
    pub capital: Capital,
    pub cash: D,
    pub hype: D,
    pub room: D,
    pub target: D,
    pub funded: D,
    pub down: bool,
    pub up: bool,
    pub resting: &'a [Due],
}
#[derive(Default)]
pub struct Ladder {
    pub targets: Vec<Due>,
    pub unavailable: u64,
    pub below_min: u64,
    pub small_bid_budget: D,
    pub small_ask_qty: D,
}

// Keep three-way splits finite in the checkpoint and assign the residue once.
pub fn ordinary_share(total: D, n: usize, rank: usize) -> D {
    let share = |k: usize| {
        if n == WEIGHTS.len() {
            total * WEIGHTS[k]
        } else {
            total / D::from(n)
        }
    };
    if rank + 1 == n {
        total - (0..rank).map(|i| share(i).trunc_with_scale(12)).sum::<D>()
    } else {
        share(rank).trunc_with_scale(12)
    }
}
impl Plan<'_> {
    pub fn build(&self) -> Result<Ladder, Risk> {
        let l = self.limits;
        self.policy.validate()?;
        if !self.grid.valid(self.at)
            || self.hole.abs_diff(0) > RADIUS as u8
            || self.mark <= D::ZERO
            || self.mark > dec!(1000000000)
            || self.funded < D::ZERO
            || self.funded > self.target
            || self.room < D::ZERO
            || self.capital.parked + self.funded > self.cash
            || self.hype < l.base + self.capital.held
        {
            return Err(Risk::Funds);
        }
        let mut result = Ladder::default();
        for buy in [true, false] {
            self.side(buy, &mut result)?;
        }
        if self.policy.bids == Bids::Continuous {
            self.append_residual(&mut result.targets)?;
        }
        Ok(result)
    }

    fn append_residual(&self, targets: &mut Vec<Due>) -> Result<(), Risk> {
        let factor = D::ONE + self.limits.fee;
        for side in [Side::Buy, Side::Sell] {
            let buy = side == Side::Buy;
            let count = targets.iter().filter(|q| q.side == side).count();
            // Bids backfill even after an empty or reduced inner plan. Offers
            // only add the fourth order to an already legal three-order plan.
            if !buy && count != 3 {
                continue;
            }
            for _ in count..usize::from(self.policy.levels) {
                let rows: Vec<_> = targets.iter().filter(|q| q.side == side).collect();
                let edge = rows
                    .iter()
                    .filter_map(|q| match q.purpose {
                        Purpose::Carry { level, .. } => Some(if buy { -level } else { level }),
                        _ => None,
                    })
                    .max();
                let mut level = self.hole;
                let mut candidate = None;
                while (-RADIUS..=RADIUS).contains(&level) {
                    level += if buy { -1 } else { 1 };
                    if !(-RADIUS..=RADIUS).contains(&level) {
                        break;
                    }
                    if edge.is_some_and(|e| if buy { -level <= e } else { level <= e }) {
                        continue;
                    }
                    let price = round_price(
                        side,
                        self.grid.center() * (D::ONE + self.grid.step()).powi(i64::from(level)),
                        2,
                    )
                    .map_err(|_| Risk::Quote)?;
                    if price < self.limits.lower || price > self.limits.upper {
                        break;
                    }
                    if if buy {
                        price < self.mark
                    } else {
                        price > self.mark
                    } {
                        candidate = Some((level, price));
                        break;
                    }
                }
                let Some((level, price)) = candidate else {
                    break;
                };
                let qty = ceil(MIN_ORDER / price);
                let used: D = rows.iter().map(|q| q.qty).sum();
                if buy {
                    let ordinary = self.cash - self.capital.parked - self.funded;
                    let committed: D = rows
                        .iter()
                        .map(|q| {
                            let dip = match q.purpose {
                                Purpose::Carry { dip, .. } => dip,
                                _ => D::ZERO,
                            };
                            q.qty * q.price * factor - dip
                        })
                        .sum();
                    if qty * price * factor > ordinary - committed || used + qty > self.room {
                        break;
                    }
                } else {
                    let held = if self.up && self.mark >= self.grid.center() {
                        self.capital.upper.max(self.capital.held)
                    } else {
                        self.capital.held
                    };
                    if (used + qty) * factor > self.hype - self.limits.base - held {
                        break;
                    }
                }
                targets.push(Due {
                    price,
                    qty,
                    time: self.at,
                    side,
                    purpose: Purpose::Carry {
                        built: self.grid.built(),
                        level,
                        extra: true,
                        dip: D::ZERO,
                    },
                });
            }
        }
        Ok(())
    }

    fn side(&self, buy: bool, out: &mut Ladder) -> Result<(), Risk> {
        let side = if buy { Side::Buy } else { Side::Sell };
        let l = self.limits;
        let mut prices = Vec::new();
        let mut level = self.hole;
        while prices.len() < usize::from(self.policy.levels) {
            level += if buy { -1 } else { 1 };
            if !(-RADIUS..=RADIUS).contains(&level) {
                break;
            }
            let raw = self.grid.center() * (D::ONE + self.grid.step()).powi(i64::from(level));
            let price = round_price(side, raw, 2).map_err(|_| Risk::Quote)?;
            if price < l.lower || price > l.upper {
                break;
            }
            let resting = self.grid.built() != self.at
                && self.resting.iter().any(|o| {
                    o.side == side
                        && o.price == price
                        && matches!(o.purpose,Purpose::Carry{built,level:k,dip,extra:false}
                    if k==level && built==self.grid.built() && dip.is_zero())
                });
            if resting
                || if buy {
                    price < self.mark
                } else {
                    price > self.mark
                }
            {
                prices.push((level, price));
            }
        }
        out.unavailable += (WEIGHTS.len() - prices.len()) as u64;
        if prices.is_empty() {
            return Ok(());
        }
        let cap = self.capital;
        let ordinary = self.cash - cap.parked - self.funded;
        let cash = if self.down {
            self.cash - cap.parked
        } else {
            ordinary
        };
        let floor = if self.up && self.mark >= self.grid.center() {
            cap.upper.max(cap.held)
        } else {
            cap.held
        };
        let factor = D::ONE + l.fee;
        let coins = (self.hype - l.base - floor).max(D::ZERO) / factor;
        let need = (self.target - self.funded + ticket(l) - ordinary).max(D::ZERO);
        let cover = ceil(need / (prices[0].1 * (D::ONE - l.fee)));
        let low = self.grid.price(-RADIUS).ok_or(Risk::Facts)?;
        let size = cap.unit.max(ceil(MIN_ORDER / low));
        for n in (1..=prices.len()).rev() {
            let slots = D::from(n);
            let unit = size * self.grid.center();
            let bid_pool = cash.min(if cap.parked.is_zero() {
                self.policy.bid_pool(l, slots, prices.len(), unit)
            } else {
                slots * unit
            });
            let ask_pool = coins.min(if n == 1 {
                size.max(cover)
            } else {
                slots * size
            });
            let mut rows = Vec::with_capacity(n);
            for (rank, &(level, price)) in prices.iter().take(n).enumerate() {
                let weight = if n == WEIGHTS.len() {
                    WEIGHTS[rank]
                } else {
                    D::ONE / slots
                };
                let budget = bid_pool * weight;
                let qty = if buy {
                    (budget / (price * factor)).min(self.room * weight)
                } else {
                    ask_pool * weight
                }
                .trunc_with_scale(2);
                if qty * price < MIN_ORDER {
                    if n == 1 {
                        out.below_min += 1;
                        if buy {
                            out.small_bid_budget += budget;
                        } else {
                            out.small_ask_qty += ask_pool * weight;
                        }
                    }
                    break;
                }
                if !buy && rank == 0 && n > 1 && price * qty * (D::ONE - l.fee) < need {
                    break;
                }
                let dip = if buy && self.down {
                    (qty * price * factor - ordinary_share(ordinary, n, rank)).max(D::ZERO)
                } else {
                    D::ZERO
                };
                rows.push(Due {
                    price,
                    qty,
                    time: self.at,
                    side,
                    purpose: Purpose::Carry {
                        built: self.grid.built(),
                        level,
                        extra: false,
                        dip,
                    },
                });
            }
            if rows.len() == n {
                for q in rows {
                    // A resting quote across the current mark may only keep its
                    // original order. Never place a new crossing replacement.
                    if (if buy {
                        q.price < self.mark
                    } else {
                        q.price > self.mark
                    }) || self.resting.iter().any(|o| {
                        o.side == q.side
                            && o.price == q.price
                            && o.qty == q.qty
                            && o.purpose == q.purpose
                    }) {
                        out.targets.push(q);
                    }
                }
                break;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use grid_strategy::candle::synthetic;

    #[test]
    fn continuous_envelope_uses_current_assets_and_only_resets_unit_on_request() {
        let limits = Limits::simulation();
        let initial = Capital {
            parked: dec!(10),
            held: D::ZERO,
            upper: D::ZERO,
            unit: dec!(0.17),
        };
        let cap = initial
            .continuous(&limits, dec!(155), dec!(3), dec!(15), dec!(65), false, true)
            .unwrap();
        assert_eq!(cap.held, D::ONE);
        assert_eq!(cap.upper, D::ONE);
        assert_eq!(cap.unit, D::ONE / dec!(1.0004) / D::from(4));
        let changed = cap
            .continuous(&limits, dec!(220), dec!(2), dec!(15), dec!(65), true, false)
            .unwrap();
        assert_eq!(changed.held, D::ONE);
        assert_eq!(changed.upper, D::ONE);
        assert_eq!(changed.unit, cap.unit);
        assert_eq!(
            changed
                .continuous(&limits, dec!(220), dec!(2), dec!(15), dec!(65), true, true)
                .unwrap()
                .unit,
            D::ZERO
        );
        assert_eq!(
            changed.continuous(&limits, dec!(24), dec!(2), dec!(15), dec!(65), false, false),
            Err(Risk::Funds)
        );
        assert_eq!(
            changed.continuous(&limits, dec!(220), dec!(2), dec!(15), D::ZERO, false, false),
            Err(Risk::Funds)
        );
    }

    #[test]
    fn a_crossed_extra_bid_does_not_anchor_the_next_ordinary_ladder() {
        let mut last = synthetic(685);
        last.close = dec!(68.929);
        let grid = RangeState::from_span(&last, last.close, dec!(1.011).powi(4)).unwrap();
        let limits = Limits::simulation();
        let plan = Plan {
            policy: Policy {
                bids: Bids::Continuous,
                levels: 4,
            },
            limits: &limits,
            grid: &grid,
            hole: 0,
            at: grid.built() + grid_strategy::BAR_MS,
            mark: dec!(68.10),
            capital: Capital {
                parked: D::ZERO,
                held: dec!(0.5),
                upper: dec!(0.5),
                unit: dec!(0.12),
            },
            cash: dec!(100),
            hype: dec!(2),
            room: dec!(10),
            target: dec!(20),
            funded: dec!(20),
            down: false,
            up: false,
            resting: &[],
        };
        let crossed = round_price(Side::Buy, grid.price(-1).unwrap(), 2).unwrap();
        assert!(crossed > plan.mark);
        for extra in [false, true] {
            let prior = Due {
                time: grid.built(),
                side: Side::Buy,
                price: crossed,
                qty: dec!(0.16),
                purpose: Purpose::Carry {
                    built: grid.built(),
                    level: -1,
                    dip: D::ZERO,
                    extra,
                },
            };
            let saved: Due = serde_json::from_slice(&serde_json::to_vec(&prior).unwrap()).unwrap();
            let proposed = Plan {
                resting: std::slice::from_ref(&saved),
                ..plan
            }
            .build()
            .unwrap();
            let bids: Vec<_> = proposed
                .targets
                .iter()
                .filter(|q| q.side == Side::Buy)
                .collect();
            assert_eq!(bids.len(), if extra { 3 } else { 4 });
            assert_eq!(bids.iter().any(|q| q.price == crossed), !extra);
        }
    }

    #[test]
    fn residual_only_spends_leftovers_and_keeps_every_inner_order() {
        let mut last = synthetic(336);
        last.close = dec!(65);
        let grid =
            RangeState::from_channel(&last, std::iter::once((dec!(64), dec!(66))), None).unwrap();
        let limits = Limits {
            cash: dec!(68),
            reserve: dec!(15),
            upper: dec!(100),
            ..Limits::simulation()
        };
        let mut plan = Plan {
            policy: Policy {
                bids: Bids::Flexible,
                levels: 4,
            },
            limits: &limits,
            grid: &grid,
            hole: 0,
            at: grid.built(),
            mark: dec!(65),
            capital: Capital {
                parked: D::ZERO,
                held: dec!(0.275),
                upper: dec!(0.55),
                unit: dec!(0.1),
            },
            cash: dec!(68),
            hype: dec!(2.1),
            room: dec!(17),
            target: dec!(15),
            funded: dec!(15),
            down: false,
            up: false,
            resting: &[],
        };
        let inner = plan.build().unwrap().targets;
        plan.policy.bids = Bids::Continuous;
        let full = plan.build().unwrap().targets;
        assert!(full.len() > inner.len());
        for q in &inner {
            assert!(full.iter().any(|t| t.price == q.price
                && t.qty == q.qty
                && t.side == q.side
                && t.purpose == q.purpose));
        }
        assert_eq!(full.iter().filter(|q| q.side == Side::Buy).count(), 4);
        let cost: D = full
            .iter()
            .filter(|q| q.side == Side::Buy)
            .map(|q| q.price * q.qty * (D::ONE + limits.fee))
            .sum();
        assert!(cost <= plan.cash - plan.funded);
        let sell: D = full
            .iter()
            .filter(|q| q.side == Side::Sell)
            .map(|q| q.qty * (D::ONE + limits.fee))
            .sum();
        assert!(sell <= plan.hype - limits.base - plan.capital.held);
        plan.policy.levels = 3;
        assert!(
            plan.build()
                .unwrap()
                .targets
                .iter()
                .filter(|q| q.side == Side::Buy)
                .count()
                <= 3
        );
        plan.cash = dec!(15);
        let empty = plan.build().unwrap().targets;
        assert!(empty.iter().all(|q| q.side != Side::Buy));
        plan.down = true;
        let ordinary = plan.build().unwrap().targets;
        assert!(ordinary.iter().any(|q| q.side == Side::Buy));
        assert!(
            ordinary
                .iter()
                .filter(|q| q.side == Side::Buy)
                .all(|q| matches!(q.purpose,Purpose::Carry{dip,..} if dip>D::ZERO))
        );
    }
}
