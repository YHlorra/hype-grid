//! A ledger belongs to one immutable (network, account, market) scope. All
//! amounts are actual asset units. An order keeps its reservation until the
//! exchange's cumulative fill agrees with the individual trades.
#![deny(clippy::float_arithmetic)]

use crate::{
    market::{Market, QuoteBounds, Side},
    signal::{Reason, Signal},
};
use rust_decimal::{Decimal as D, dec};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

const ZERO: D = D::ZERO;
const ONE: D = D::ONE;
pub use crate::market::MIN_ORDER;
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Risk {
    #[error("invalid budget, inventory or limits")]
    Limits,
    #[error("unknown or inconsistent exchange facts")]
    Facts,
    #[error("duplicate identifier or contradictory event")]
    Conflict,
    #[error("order ownership not proven")]
    Ownership,
    #[error("unresolved order outcome")]
    Uncertain,
    #[error("protection blocks this order")]
    Protected,
    #[error("insufficient cash or inventory")]
    Funds,
    #[error("invalid price, size, notional or book")]
    Quote,
    #[error("invalid execution amount or fee")]
    Fill,
    #[error("sell price below lot floor")]
    Cost,
    #[error("outdated signal or book")]
    Stale,
}

fn bounded(v: D) -> bool {
    v >= ZERO && v <= dec!(1000000000) && v.normalize().scale() <= 12
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Limits {
    pub cash: D,
    pub base: D,
    pub maximum: D,
    pub reserve: D,
    pub lower: D,
    pub upper: D,
    pub fee: D,
    pub profit: D,
}
impl Limits {
    pub fn simulation() -> Self {
        Self {
            cash: dec!(480),
            base: ONE,
            maximum: dec!(16),
            reserve: dec!(120),
            lower: dec!(20),
            upper: dec!(180),
            fee: dec!(0.0004),
            profit: dec!(0.01),
        }
    }
    pub fn validate(&self) -> Result<(), Risk> {
        if ![
            self.cash,
            self.base,
            self.maximum,
            self.reserve,
            self.lower,
            self.upper,
            self.fee,
            self.profit,
        ]
        .into_iter()
        .all(bounded)
            || self.base < ONE
            || self.base > self.maximum
            || self.reserve > self.cash
            || self.lower == ZERO
            || self.lower >= self.upper
            || self.fee > dec!(0.05)
            || self.profit > ONE
        {
            return Err(Risk::Limits);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Lot {
    pub source: String,
    pub time: i64,
    pub qty: D,
    pub cost: D,
}
impl Lot {
    pub fn floor(&self, l: &Limits) -> D {
        self.cost / self.qty * (ONE + l.profit) / (ONE - l.fee)
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Allocation {
    pub source: String,
    pub qty: D,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Purpose {
    Grid,
    Support,
    Pair,
    Remainder,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    Prepared,
    Unknown,
    Open,
    Cancelling,
    Reconciling,
    Closed,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Order {
    pub id: String,
    pub oid: Option<u64>,
    pub side: Side,
    pub price: D,
    pub qty: D,
    pub filled: D,
    pub phase: Phase,
    pub purpose: Purpose,
    pub created: i64,
    pub lots: Vec<Allocation>,
    // A reservation exception must never survive a process restart.
    #[serde(skip)]
    support: bool,
    terminal: Option<D>,
}
impl Order {
    /// Only an unacknowledged placement can expire without an exchange order.
    pub fn unacknowledged(&self) -> bool {
        self.phase == Phase::Unknown
            && self.oid.is_none()
            && self.terminal.is_none()
            && self.filled == ZERO
            && self.created > 0
    }

    fn close(&mut self) {
        self.phase = Phase::Closed;
        self.support = false;
    }
    pub fn remaining(&self) -> D {
        if self.phase == Phase::Closed {
            ZERO
        } else {
            self.qty - self.filled
        }
    }
    pub fn pending(&self) -> bool {
        matches!(
            self.phase,
            Phase::Unknown | Phase::Cancelling | Phase::Reconciling
        )
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Token {
    HYPE,
    USDC,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fill {
    pub oid: u64,
    pub tid: u64,
    pub time: i64,
    pub side: Side,
    pub price: D,
    pub qty: D,
    pub fee: D,
    pub token: Token,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Due {
    pub side: Side,
    pub price: D,
    pub qty: D,
    pub time: i64,
    pub purpose: Purpose,
}

/// Snapshot of independent exchange evidence. Free excludes reported holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub total_hype: D,
    pub total_cash: D,
    pub free_hype: D,
    pub free_cash: D,
    pub manual_buys: D,
    pub manual_sells: D,
    pub manual_cost: D,
    pub reported: Vec<u64>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Available {
    pub cash: D,
    pub hype: D,
    pub room: D,
    pub locked_cash: D,
    pub locked_hype: D,
    pub gap: D,
}

/// Derived indexes are rebuilt from the original checkpoint map. Cloning a
/// candidate ledger shares immutable history until an order actually changes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(try_from = "BTreeMap<String, Order>")]
struct Orders {
    rows: Arc<BTreeMap<String, Order>>,
    active: BTreeSet<String>,
    by_oid: Arc<BTreeMap<u64, String>>,
}

impl Serialize for Orders {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.rows.serialize(serializer)
    }
}

impl TryFrom<BTreeMap<String, Order>> for Orders {
    type Error = Risk;

    fn try_from(rows: BTreeMap<String, Order>) -> Result<Self, Risk> {
        let mut active = BTreeSet::new();
        let mut by_oid = BTreeMap::new();
        for (id, o) in &rows {
            if id != &o.id
                || o.oid
                    .is_some_and(|oid| oid == 0 || by_oid.insert(oid, id.clone()).is_some())
            {
                return Err(Risk::Ownership);
            }
            if o.phase != Phase::Closed {
                active.insert(id.clone());
            }
        }
        Ok(Self {
            rows: Arc::new(rows),
            active,
            by_oid: Arc::new(by_oid),
        })
    }
}

impl Orders {
    fn update(&mut self, id: &str) -> Result<&mut Order, Risk> {
        Arc::make_mut(&mut self.rows)
            .get_mut(id)
            .ok_or(Risk::Ownership)
    }

    fn close(&mut self, id: &str) -> Result<(), Risk> {
        self.update(id)?.close();
        self.active.remove(id);
        Ok(())
    }
}

/// Preserve the checkpoint's original keys and ordering. The two indexes
/// serve different checks: completeness of the inclusive replay window and
/// prior partial fills of orders whose status is being verified.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(try_from = "BTreeMap<String, Fill>")]
struct Fills(Arc<FillIndex>);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct FillIndex {
    rows: BTreeMap<String, Fill>,
    by_time: BTreeMap<(i64, u64, u64), String>,
    by_order: BTreeMap<u64, BTreeSet<String>>,
}

impl Serialize for Fills {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.rows.serialize(serializer)
    }
}

impl TryFrom<BTreeMap<String, Fill>> for Fills {
    type Error = Risk;

    fn try_from(rows: BTreeMap<String, Fill>) -> Result<Self, Risk> {
        let mut fills = Self::default();
        for (key, f) in rows {
            if key != format!("{}:{}", f.oid, f.tid) {
                return Err(Risk::Conflict);
            }
            fills.insert(key, f);
        }
        Ok(fills)
    }
}

impl Fills {
    fn insert(&mut self, key: String, f: Fill) {
        let index = Arc::make_mut(&mut self.0);
        index.by_time.insert((f.time, f.oid, f.tid), key.clone());
        index.by_order.entry(f.oid).or_default().insert(key.clone());
        index.rows.insert(key, f);
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ledger {
    limits: Limits,
    // Required on restore: a missing mode must not silently disable live reservations.
    live: bool,
    cash: D,
    initial_hype: D,
    #[serde(default)]
    initial_equity: Option<D>,
    lots: Vec<Lot>,
    orders: Orders,
    fills: Fills,
    pub(crate) due: Vec<Due>,
    last_close: i64,
    direction: i8,
    released: bool,
    #[serde(default)]
    pub(crate) support_grid: Option<([D; 4], D)>,
    halted: bool,
    serial: u64,
    scope: String,
}
impl Ledger {
    pub fn new(scope: String, limits: Limits, mut lots: Vec<Lot>) -> Result<Self, Risk> {
        limits.validate()?;
        let mut initial_hype = limits.base;
        let mut seen = std::collections::BTreeSet::new();
        for lot in &lots {
            if lot.time <= 0
                || lot.source.trim().is_empty()
                || !seen.insert(&lot.source)
                || !bounded(lot.qty)
                || !bounded(lot.cost)
                || lot.qty == ZERO
                || lot.cost == ZERO
            {
                return Err(Risk::Limits);
            }
            initial_hype += lot.qty;
        }
        if initial_hype > limits.maximum || scope.trim().is_empty() {
            return Err(Risk::Limits);
        }
        lots.sort_by_key(|l| l.time);
        Ok(Self {
            scope,
            cash: limits.cash,
            limits,
            live: false,
            initial_hype,
            initial_equity: None,
            lots,
            orders: Orders::default(),
            fills: Fills::default(),
            due: Vec::new(),
            last_close: 0,
            direction: 0,
            released: false,
            support_grid: None,
            halted: false,
            serial: 0,
        })
    }
    /// A HYPE rebate can increase a buy and a HYPE fee can increase a sale's debit.
    pub fn new_live(scope: String, limits: Limits, lots: Vec<Lot>) -> Result<Self, Risk> {
        let mut ledger = Self::new(scope, limits, lots)?;
        ledger.live = true;
        Ok(ledger)
    }
    pub(crate) fn hype_factor(&self) -> D {
        if self.live {
            ONE + self.limits.fee.abs()
        } else {
            ONE
        }
    }
    pub fn limits(&self) -> &Limits {
        &self.limits
    }
    pub fn cash(&self) -> D {
        self.cash
    }
    pub fn hype(&self) -> D {
        self.limits.base + self.lots.iter().map(|l| l.qty).sum::<D>()
    }
    pub fn initial_hype(&self) -> D {
        self.initial_hype
    }
    pub fn opening_equity(&self, fallback_mark: D) -> D {
        let qty = self.lots.iter().map(|lot| lot.qty).sum::<D>();
        let unit = self
            .lots
            .iter()
            .map(|lot| lot.cost)
            .sum::<D>()
            .checked_div(qty)
            .unwrap_or(fallback_mark);
        self.limits.cash + self.initial_hype * unit
    }
    pub fn initial_equity_or(&self, mark: D) -> D {
        self.initial_equity
            .unwrap_or_else(|| self.opening_equity(mark))
    }
    pub fn lots(&self) -> &[Lot] {
        &self.lots
    }
    pub fn active(&self) -> impl Iterator<Item = &Order> {
        self.orders.active.iter().map(|id| &self.orders.rows[id])
    }
    pub fn fills(&self) -> impl Iterator<Item = &Fill> {
        self.fills.0.rows.values()
    }
    pub fn fills_from(&self, start: i64) -> impl DoubleEndedIterator<Item = &Fill> {
        let index = &self.fills.0;
        index
            .by_time
            .range((start, 0, 0)..)
            .map(|(_, key)| &index.rows[key])
    }
    #[cfg(feature = "app")]
    pub(crate) fn order_fills(&self, oid: u64) -> impl Iterator<Item = &Fill> {
        let index = &self.fills.0;
        index
            .by_order
            .get(&oid)
            .into_iter()
            .flatten()
            .map(|key| &index.rows[key])
    }
    pub fn known_oids(&self) -> impl Iterator<Item = u64> {
        self.orders.by_oid.keys().copied()
    }
    pub fn order_by_oid(&self, oid: u64) -> Option<&Order> {
        self.orders.by_oid.get(&oid).map(|id| &self.orders.rows[id])
    }
    pub fn order(&self, id: &str) -> Option<&Order> {
        self.orders.rows.get(id)
    }
    pub fn released(&self) -> bool {
        self.released
    }
    pub fn reserve(&self) -> D {
        if self.released {
            ZERO
        } else {
            self.limits.reserve
        }
    }
    pub fn halted(&self) -> bool {
        self.halted
    }
    pub fn direction(&self) -> i8 {
        self.direction
    }
    pub fn obligations(&self) -> &[Due] {
        &self.due
    }
    pub fn last_close(&self) -> i64 {
        self.last_close
    }
    pub fn excess(&self, mark: D) -> D {
        self.cash - self.limits.cash + (self.hype() - self.initial_hype) * mark
    }
    pub fn set_crash(&mut self, active: bool) {
        self.halted = active;
        if active {
            self.lock_reserve();
        }
    }
    pub(crate) fn lock_reserve(&mut self) {
        self.released = false;
        self.support_grid = None;
    }
    /// Returns true exactly once per decision. Stale catch-up bars may revoke
    /// an old release, but cannot grant a new one.
    pub fn observe(&mut self, s: &Signal, fresh: bool, crash: bool) -> Result<bool, Risk> {
        if crash {
            self.set_crash(true);
        }
        if s.close_ms < self.last_close {
            return Err(Risk::Stale);
        }
        if s.close_ms == self.last_close {
            return Ok(false);
        }
        if self.last_close != 0 && s.close_ms - self.last_close != crate::BAR_MS {
            return Err(Risk::Stale);
        }
        if s.dip_release
            && !(self.direction < 0
                && s.side == 0
                && s.rebuild
                && matches!(s.reason, Reason::Reclaim | Reason::Range))
        {
            return Err(Risk::Facts);
        }
        if self.last_close == 0 && self.initial_equity.is_none() {
            self.initial_equity = Some(self.opening_equity(s.close));
        }
        self.last_close = s.close_ms;
        self.direction = s.side;
        if s.side < 0 || self.halted || s.rebuild {
            self.released = fresh && s.dip_release && !self.halted;
        }
        self.support_grid =
            if fresh && s.established && s.side == 0 && !self.halted && self.reserve() > ZERO {
                D::try_from(s.step)
                    .ok()
                    .filter(|v| *v > ZERO && *v < ONE)
                    .map(|step| (s.bids, step))
            } else {
                None
            };
        if s.rebuild {
            self.due.clear();
        }
        Ok(true)
    }
    pub fn simulated_account(&self) -> Account {
        let mut a = Account {
            total_hype: self.hype(),
            total_cash: self.cash,
            free_hype: self.hype(),
            free_cash: self.cash,
            manual_buys: ZERO,
            manual_sells: ZERO,
            manual_cost: ZERO,
            reported: vec![],
        };
        for o in self.active() {
            if let Some(id) = o.oid {
                a.reported.push(id);
                match o.side {
                    Side::Buy => a.free_cash -= o.price * o.remaining(),
                    Side::Sell => a.free_hype -= o.remaining(),
                }
            }
        }
        a
    }
    pub fn available(&self, a: &Account) -> Result<Available, Risk> {
        if ![
            a.total_hype,
            a.total_cash,
            a.free_hype,
            a.free_cash,
            a.manual_buys,
            a.manual_sells,
            a.manual_cost,
        ]
        .into_iter()
        .all(|v| v >= ZERO && v <= dec!(1000000000000))
            || a.free_hype > a.total_hype
            || a.free_cash > a.total_cash
            || a.total_hype < self.hype()
            || a.total_cash < self.cash
            || (a.manual_buys == ZERO) != (a.manual_cost == ZERO)
        {
            return Err(Risk::Facts);
        }
        let (mut buy, mut sell, mut cost, mut pending_cash, mut pending_hype) =
            (ZERO, ZERO, ZERO, ZERO, ZERO);
        for o in self.active() {
            let qty = o.remaining();
            let known = o.oid.is_some_and(|id| a.reported.contains(&id));
            match o.side {
                Side::Buy => {
                    let amt = qty * o.price;
                    buy += qty;
                    cost += amt * (ONE + self.limits.fee);
                    pending_cash += amt * self.limits.fee;
                    if !known {
                        pending_cash += amt;
                    }
                }
                Side::Sell => {
                    sell += qty;
                    if !known {
                        pending_hype += qty;
                    }
                }
            }
        }
        let factor = self.hype_factor();
        // Exchange holds already include manual and reported principal, but
        // their possible HYPE fees still need backing in the free balance.
        pending_hype += (a.manual_sells + sell) * (factor - ONE);
        pending_cash += a.manual_cost * (factor - ONE);
        let room = self.limits.maximum - a.total_hype - (a.manual_buys + buy) * factor;
        sell *= factor;
        let account_hype = a.total_hype - a.manual_sells * factor - sell - self.limits.base;
        if room < ZERO
            || account_hype < ZERO
            || (self.live && pending_hype > a.free_hype)
            || self.hype() - sell < self.limits.base
            || cost > self.cash
            || a.total_cash - a.manual_cost < cost
        {
            return Err(Risk::Funds);
        }
        let cash = (self.cash - cost)
            .min(a.free_cash - pending_cash)
            .min(a.total_cash - a.manual_cost * factor - cost)
            - self.reserve();
        let hype = (self.hype() - self.limits.base - sell)
            .min(a.free_hype - pending_hype)
            .min(account_hype);
        Ok(Available {
            cash: cash.max(ZERO),
            hype: hype.max(ZERO),
            room,
            locked_cash: cost,
            locked_hype: sell,
            gap: (-cash).max(ZERO),
        })
    }
    pub(crate) fn free_lots(&self) -> impl Iterator<Item = (&Lot, D)> {
        self.lots.iter().filter_map(|lot| {
            let used: D = self
                .active()
                .flat_map(|o| &o.lots)
                .filter(|r| r.source == lot.source)
                .map(|r| r.qty)
                .sum();
            (lot.qty > used).then_some((lot, lot.qty - used))
        })
    }
    fn allocation(&self, price: D, mut qty: D) -> Result<Vec<Allocation>, Risk> {
        let mut out = vec![];
        for (lot, free) in self.free_lots() {
            let part = qty.min(free);
            if price < lot.floor(&self.limits) {
                return Err(Risk::Cost);
            }
            out.push(Allocation {
                source: lot.source.clone(),
                qty: part,
            });
            qty -= part;
            if qty == ZERO {
                return Ok(out);
            }
        }
        Err(Risk::Funds)
    }
    pub fn prepare(
        &mut self,
        market: &Market,
        account: &Account,
        bounds: QuoteBounds,
        due: Due,
    ) -> Result<String, Risk> {
        use sha2::{Digest, Sha256};
        if self.direction != 0
            || self.halted
            || self.last_close == 0
            || due.time < self.last_close
            || due.time - self.last_close >= crate::BAR_MS
        {
            return Err(Risk::Protected);
        }
        if self.active().any(Order::pending) {
            return Err(Risk::Uncertain);
        }
        let Due {
            price, qty, side, ..
        } = due;
        if !bounded(price)
            || !bounded(qty)
            || !bounded(bounds.best_bid)
            || !bounded(bounds.best_ask)
            || bounds.min_price != self.limits.lower
            || bounds.max_price != self.limits.upper
        {
            return Err(Risk::Quote);
        }
        let mid = (bounds.best_bid + bounds.best_ask) / D::TWO;
        if (side == Side::Buy && price >= mid)
            || (side == Side::Sell && price <= mid)
            || self.active().any(|o| o.price == price)
            || self.active().filter(|o| o.side == side).count() >= 4
        {
            return Err(Risk::Quote);
        }
        let serial = self.serial.checked_add(1).ok_or(Risk::Limits)?;
        let hash = format!("{:x}", Sha256::digest(format!("{}:{serial}", self.scope)));
        let id = format!("0x{}", &hash[..32]);
        market
            .alo_order(side, price, qty, &id, bounds)
            .map_err(|_| Risk::Quote)?;
        let funds = self.available(account)?;
        let exposure = qty * self.hype_factor();
        let support = due.purpose == Purpose::Support;
        // Do not trust an order label or a previously queued price.
        if support
            && (side != Side::Buy || self.support_bid(market, &funds, mid)? != Some((price, qty)))
        {
            return Err(Risk::Funds);
        }
        let lots = match side {
            Side::Buy
                if exposure <= funds.room
                    && (support || qty * price * (ONE + self.limits.fee) <= funds.cash) =>
            {
                vec![]
            }
            Side::Sell if exposure <= funds.hype => self.allocation(price, exposure)?,
            _ => return Err(Risk::Funds),
        };
        if self.orders.rows.contains_key(&id) {
            return Err(Risk::Conflict);
        }
        self.orders.active.insert(id.clone());
        Arc::make_mut(&mut self.orders.rows).insert(
            id.clone(),
            Order {
                id: id.clone(),
                oid: None,
                side,
                price,
                qty,
                filled: ZERO,
                phase: Phase::Prepared,
                purpose: due.purpose,
                created: due.time,
                lots,
                support,
                terminal: None,
            },
        );
        self.serial = serial;
        Ok(id)
    }
    /// The account already includes this order's full worst-case debit.
    pub fn buy_funded(&self, order: &Order, funds: &Available) -> bool {
        if order.purpose != Purpose::Support {
            return funds.gap == ZERO;
        }
        order.support
            && self.support_grid.is_some()
            && funds.gap <= self.reserve()
            && !self
                .active()
                .any(|o| o.side == Side::Buy && o.id != order.id)
    }
    /// Persist this transition BEFORE dispatch. A restart cannot tell which
    /// side of the network write it observed, so it queries instead of retrying.
    pub fn dispatch(&mut self, id: &str) -> Result<(), Risk> {
        self.dispatch_checked(id, &self.simulated_account())
    }
    pub fn dispatch_checked(&mut self, id: &str, account: &Account) -> Result<(), Risk> {
        let o = self.orders.rows.get(id).ok_or(Risk::Ownership)?;
        if o.phase != Phase::Prepared || self.active().any(Order::pending) {
            return Err(Risk::Uncertain);
        }
        if self.direction != 0 || self.halted {
            return Err(Risk::Protected);
        }
        if o.created < self.last_close {
            return Err(Risk::Stale);
        }
        let funds = self.available(account)?;
        if o.side == Side::Buy && !self.buy_funded(o, &funds) {
            return Err(Risk::Funds);
        }
        self.orders.update(id)?.phase = Phase::Unknown;
        Ok(())
    }
    pub fn rejected(&mut self, id: &str) -> Result<(), Risk> {
        let o = self.orders.update(id)?;
        if o.oid.is_some() || !matches!(o.phase, Phase::Prepared | Phase::Unknown) {
            return Err(Risk::Conflict);
        }
        o.terminal = Some(ZERO);
        self.orders.close(id)
    }
    pub fn ack(&mut self, id: &str, oid: u64) -> Result<(), Risk> {
        if oid == 0 {
            return Err(Risk::Conflict);
        }
        if let Some(known) = self.orders.by_oid.get(&oid) {
            return if known == id {
                Ok(())
            } else {
                Err(Risk::Conflict)
            };
        }
        let o = self.orders.update(id)?;
        if o.phase != Phase::Unknown || o.oid.is_some() {
            return Err(Risk::Conflict);
        }
        o.oid = Some(oid);
        o.phase = Phase::Open;
        Arc::make_mut(&mut self.orders.by_oid).insert(oid, id.to_owned());
        Ok(())
    }
    pub fn cancel(&mut self, id: &str, oid: u64) -> Result<(), Risk> {
        let o = self.orders.update(id)?;
        if o.oid != Some(oid) || o.phase != Phase::Open {
            return Err(Risk::Ownership);
        }
        o.phase = Phase::Cancelling;
        Ok(())
    }
    #[cfg(feature = "app")]
    pub(crate) fn undo_cancel(&mut self, id: &str) -> Result<(), Risk> {
        let o = self.orders.update(id)?;
        if o.phase != Phase::Cancelling {
            return Err(Risk::Conflict);
        }
        o.phase = Phase::Open;
        Ok(())
    }
    pub fn terminal(&mut self, id: &str, oid: u64, cumulative: D) -> Result<(), Risk> {
        let o = self.orders.update(id)?;
        if o.oid != Some(oid) {
            return Err(Risk::Ownership);
        }
        if cumulative < o.filled
            || cumulative > o.qty
            || o.terminal.is_some_and(|v| v != cumulative)
        {
            return Err(Risk::Conflict);
        }
        o.terminal = Some(cumulative);
        if cumulative == o.filled {
            self.orders.close(id)?;
        } else {
            o.phase = Phase::Reconciling;
        }
        Ok(())
    }
    pub fn fill(&mut self, id: &str, f: Fill) -> Result<bool, Risk> {
        let mut o = self.orders.rows.get(id).cloned().ok_or(Risk::Ownership)?;
        if o.oid != Some(f.oid) || o.side != f.side {
            return Err(Risk::Ownership);
        }
        let key = format!("{}:{}", f.oid, f.tid);
        if let Some(old) = self.fills.0.rows.get(&key) {
            return if old == &f {
                Ok(false)
            } else {
                Err(Risk::Conflict)
            };
        }
        if o.phase == Phase::Closed
            || f.time < o.created
            || f.tid == 0
            || !bounded(f.price)
            || !bounded(f.qty)
            || !bounded(f.fee.abs())
            || f.qty <= ZERO
            || f.price <= ZERO
            || f.qty > o.remaining()
            || o.terminal.is_some_and(|n| o.filled + f.qty > n)
            || (o.side == Side::Buy && f.price > o.price)
            || (o.side == Side::Sell && f.price < o.price)
        {
            return Err(Risk::Fill);
        }
        let gross = f.qty * f.price;
        let (base_fee, quote_fee, basis) = match f.token {
            Token::HYPE => (f.fee, ZERO, f.qty),
            Token::USDC => (ZERO, f.fee, gross),
        };
        if base_fee.abs() >= f.qty
            || quote_fee.abs() >= gross
            || (self.live && f.fee.abs() > basis * self.limits.fee.abs())
        {
            return Err(Risk::Fill);
        }
        let mut lots = self.lots.clone();
        let (cash, side, price, qty) = match f.side {
            Side::Buy => {
                let qty = f.qty - base_fee;
                let cost = gross + quote_fee;
                let source = format!("fill:{key}");
                if lots.iter().any(|l| l.source == source)
                    || self.cash < cost
                    || self.hype() + qty > self.limits.maximum
                {
                    return Err(Risk::Funds);
                }
                let lot = Lot {
                    source,
                    time: f.time,
                    qty,
                    cost,
                };
                let price = lot.floor(&self.limits);
                let pos = lots.partition_point(|l| (l.time, &l.source) <= (lot.time, &lot.source));
                lots.insert(pos, lot);
                (self.cash - cost, Side::Sell, price, qty)
            }
            Side::Sell => {
                // Live orders have their own fee allocation. Only the simulation
                // may need free FIFO inventory for an unexpected positive base fee.
                let unreserved = if self.live { ZERO } else { base_fee.max(ZERO) };
                let mut fee_left = unreserved;
                for lot in &mut lots {
                    if fee_left == ZERO {
                        break;
                    }
                    let locked: D = self
                        .active()
                        .flat_map(|r| &r.lots)
                        .filter(|a| a.source == lot.source)
                        .map(|a| a.qty)
                        .sum();
                    let take = (lot.qty - locked).max(ZERO).min(fee_left);
                    if take > ZERO {
                        lot.cost = lot.cost * (lot.qty - take) / lot.qty;
                        lot.qty -= take;
                        fee_left -= take;
                    }
                }
                if fee_left != ZERO {
                    return Err(Risk::Funds);
                }
                let debit = f.qty + base_fee - unreserved;
                let mut left = debit;
                for a in &mut o.lots {
                    if left == ZERO {
                        break;
                    }
                    let taken = left.min(a.qty);
                    let lot = lots
                        .iter_mut()
                        .find(|l| l.source == a.source)
                        .ok_or(Risk::Funds)?;
                    if lot.qty < taken {
                        return Err(Risk::Funds);
                    }
                    lot.cost = lot.cost * (lot.qty - taken) / lot.qty;
                    lot.qty -= taken;
                    a.qty -= taken;
                    left -= taken;
                }
                if left != ZERO {
                    return Err(Risk::Funds);
                }
                // Release only this fill's unused reservation, including any rebate.
                let mut refund = f.qty * self.hype_factor() - debit;
                for a in &mut o.lots {
                    let part = refund.min(a.qty);
                    a.qty -= part;
                    refund -= part;
                }
                lots.retain(|l| l.qty > ZERO);
                o.lots.retain(|a| a.qty > ZERO);
                let factor = (ONE + self.limits.profit)
                    / ((ONE - self.limits.fee) * (ONE - self.limits.fee));
                (
                    self.cash + gross - quote_fee,
                    Side::Buy,
                    f.price / factor,
                    f.qty + base_fee,
                )
            }
        };
        o.filled += f.qty;
        if o.filled == o.qty || o.terminal == Some(o.filled) {
            o.close();
            self.orders.active.remove(id);
            o.terminal = Some(o.filled);
        }
        self.cash = cash;
        self.lots = lots;
        self.due.push(Due {
            side,
            price,
            qty,
            time: f.time,
            purpose: Purpose::Pair,
        });
        Arc::make_mut(&mut self.orders.rows).insert(o.id.clone(), o);
        self.fills.insert(key, f);
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ledger(lots: Vec<Lot>) -> Ledger {
        Ledger::new("test-opening".into(), Limits::simulation(), lots).unwrap()
    }

    fn signal() -> Signal {
        let mut model = crate::signal::Model::new("@107");
        for i in 0..=crate::WARMUP as u64 {
            let bar = crate::simulation::synthetic(i);
            model.push(bar.clone(), bar.close_ms()).unwrap();
        }
        model.signal().unwrap().clone()
    }

    #[test]
    fn opening_equity_uses_weighted_lot_cost_for_all_initial_inventory() {
        let l = ledger(vec![
            Lot {
                source: "first".into(),
                time: 1,
                qty: dec!(1),
                cost: dec!(50),
            },
            Lot {
                source: "second".into(),
                time: 2,
                qty: dec!(3),
                cost: dec!(270),
            },
        ]);
        assert_eq!(l.opening_equity(dec!(100)), dec!(880));
        assert_eq!(l.initial_equity_or(dec!(120)), dec!(880));
        assert_eq!(ledger(vec![]).opening_equity(dec!(100)), dec!(580));
    }

    #[test]
    fn first_observation_freezes_equity_and_rejects_duplicate_or_stale_changes() {
        let mut l = ledger(vec![]);
        let mut s = signal();
        s.close = dec!(100);
        assert_eq!(l.observe(&s, true, false), Ok(true));
        assert_eq!(l.initial_equity, Some(dec!(580)));
        s.close = dec!(150);
        assert_eq!(l.observe(&s, true, false), Ok(false));
        s.close_ms -= crate::BAR_MS;
        assert_eq!(l.observe(&s, true, false), Err(Risk::Stale));
        s.close_ms += crate::BAR_MS * 2;
        assert_eq!(l.observe(&s, true, false), Ok(true));
        assert_eq!(l.initial_equity_or(dec!(200)), dec!(580));
    }

    #[test]
    fn old_checkpoint_restores_without_freezing_a_new_baseline() {
        let mut l = ledger(vec![Lot {
            source: "opening".into(),
            time: 1,
            qty: dec!(2),
            cost: dec!(160),
        }]);
        let mut s = signal();
        l.observe(&s, true, false).unwrap();
        let mut checkpoint = serde_json::to_value(l).unwrap();
        checkpoint.as_object_mut().unwrap().remove("initial_equity");
        let mut restored: Ledger = serde_json::from_value(checkpoint).unwrap();
        assert_eq!(restored.initial_equity, None);
        assert_eq!(restored.initial_equity_or(dec!(100)), dec!(720));
        s.close_ms += crate::BAR_MS;
        s.close = dec!(150);
        restored.observe(&s, true, false).unwrap();
        assert_eq!(restored.initial_equity, None);
        assert_eq!(restored.initial_equity_or(dec!(200)), dec!(720));
    }
}
