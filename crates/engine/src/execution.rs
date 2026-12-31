//! Single-writer execution state. The caller must commit each transition before
//! exposing its output to the signer or transport. No credentials in this module.
use crate::{
    BAR_MS, CHECKPOINT_BARS, HOUR_MS, MAX_CHECKPOINT_AGE_MS, WARMUP,
    authority::{Access, Authority, Backoff, Binding, Checks, Nonce, Probe},
    candle::Candle,
    crash::Circuit,
    evidence::{Outcome, Snapshot},
    ledger::{Due, Ledger, Order, Phase, Purpose, QuotePurpose, Risk, Target},
    market::{AloOrder, MAX_BATCH_ORDERS, Market, OrderIdentity, OwnedCancel, Side},
    planner::{Book, should_cancel},
    reconcile::{Evidence, Reconciled, reconcile_known},
    signal::Model,
};
use rust_decimal::Decimal as D;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

const SUBMISSION_TTL_MS: i64 = 9_000;
const MAX_SIGNAL_DELAY_MS: i64 = 5_000;

#[derive(Clone, Serialize)]
#[serde(untagged)]
pub enum Action {
    Place(AloOrder),
    Cancel(OwnedCancel),
}

/// One order, as in the original single-order API.
pub struct Pending {
    pub action: Action,
    pub id: String,
    pub nonce: u64,
    pub deadline: i64,
}
impl Pending {
    pub fn to_batch(&self) -> BatchPending {
        BatchPending {
            action: self.action.clone(),
            ids: vec![self.id.clone()],
            nonce: self.nonce,
            deadline: self.deadline,
        }
    }
}
pub struct BatchPending {
    pub action: Action,
    pub ids: Vec<String>,
    pub nonce: u64,
    pub deadline: i64,
}
/// Single-order and batch writers share every accounting transition. A
/// single-order client must never silently claim just one member of a batch.
pub type Session = ExecutionState<String, Purpose>;
pub type BatchSession = ExecutionState<Vec<String>, QuotePurpose>;

#[derive(Deserialize)]
#[serde(untagged)]
enum SavedIds {
    One(String),
    Many(Vec<String>),
}

mod sealed {
    pub trait Ids {}
    impl Ids for String {}
    impl Ids for Vec<String> {}
}

#[doc(hidden)]
pub trait SubmissionIds: Sized + sealed::Ids {
    const CAPACITY: usize;
    fn retain_ids(&mut self, keep: impl Fn(&str) -> bool) -> bool;
    fn from_ids(ids: Vec<String>) -> Result<Self, Risk>;
    fn ids(&self) -> &[String];
}
impl SubmissionIds for String {
    const CAPACITY: usize = 1;
    fn retain_ids(&mut self, keep: impl Fn(&str) -> bool) -> bool {
        keep(self)
    }
    fn from_ids(mut ids: Vec<String>) -> Result<Self, Risk> {
        if ids.len() != 1 {
            return Err(Risk::Conflict);
        }
        Ok(ids.pop().unwrap())
    }
    fn ids(&self) -> &[String] {
        std::slice::from_ref(self)
    }
}
impl SubmissionIds for Vec<String> {
    const CAPACITY: usize = MAX_BATCH_ORDERS;
    fn retain_ids(&mut self, keep: impl Fn(&str) -> bool) -> bool {
        self.retain(|s| keep(s));
        !self.is_empty()
    }
    fn from_ids(ids: Vec<String>) -> Result<Self, Risk> {
        if !(1..=MAX_BATCH_ORDERS).contains(&ids.len())
            || ids.iter().enumerate().any(|(i, id)| ids[..i].contains(id))
        {
            return Err(Risk::Conflict);
        }
        Ok(ids)
    }
    fn ids(&self) -> &[String] {
        self
    }
}
impl SavedIds {
    fn decode<I: SubmissionIds, E: serde::de::Error>(self) -> Result<I, E> {
        I::from_ids(match self {
            Self::One(id) => vec![id],
            Self::Many(ids) => ids,
        })
        .map_err(E::custom)
    }
}
fn preparing_ids<'de, T: serde::Deserializer<'de>, I: SubmissionIds>(
    de: T,
) -> Result<Option<I>, T::Error> {
    Option::<SavedIds>::deserialize(de)?
        .map(SavedIds::decode)
        .transpose()
}
fn placement_ids<'de, T: serde::Deserializer<'de>, I: SubmissionIds>(
    de: T,
) -> Result<Option<(I, i64)>, T::Error> {
    Option::<(SavedIds, i64)>::deserialize(de)?
        .map(|(ids, at)| Ok((ids.decode()?, at)))
        .transpose()
}
#[derive(Serialize)]
#[serde(untagged)]
enum WireIds<'a> {
    Single(&'a str),
    Batch(&'a [String]),
}
impl<'a> WireIds<'a> {
    fn new<I: SubmissionIds>(ids: &'a I) -> Self {
        match ids.ids() {
            [one] => Self::Single(one),
            many => Self::Batch(many),
        }
    }
}
fn save_preparing<I: SubmissionIds, S: serde::Serializer>(
    ids: &Option<I>,
    s: S,
) -> Result<S::Ok, S::Error> {
    ids.as_ref().map(WireIds::new).serialize(s)
}
fn save_placement<I: SubmissionIds, S: serde::Serializer>(
    ids: &Option<(I, i64)>,
    s: S,
) -> Result<S::Ok, S::Error> {
    ids.as_ref().map(|(k, t)| (WireIds::new(k), t)).serialize(s)
}
impl Action {
    fn count(&self) -> usize {
        match self {
            Self::Place(a) => a.len(),
            Self::Cancel(a) => a.len(),
        }
    }
    fn append(&mut self, item: Self) -> Result<(), Risk> {
        match (self, item) {
            (Self::Place(a), Self::Place(b)) => a.append(b),
            (Self::Cancel(a), Self::Cancel(b)) => a.append(b),
            _ => return Err(Risk::Conflict),
        }
        .map_err(|_| Risk::Conflict)
    }
}
#[derive(Serialize, Deserialize)]
#[serde(bound(
    serialize = "I: SubmissionIds, Q: Serialize",
    deserialize = "I: SubmissionIds, Q: Deserialize<'de>"
))]
pub struct ExecutionState<I, Q> {
    pub authority: Authority,
    pub ledger: Ledger,
    pub circuit: Circuit,
    pub nonce: Nonce,
    pub started: i64,
    pub last_sync: i64,
    pub reset: bool,
    pub queue: VecDeque<Due<Q>>,
    /// Durable risk work, not authority to cancel. Re-prove ownership at dispatch.
    pub withdrawals: Vec<String>,
    pub backoff: std::collections::BTreeMap<String, Backoff>,
    pub cancel_deadlines: std::collections::BTreeMap<String, i64>,
    // All members of one submission share an expiry. Only unresolved IDs remain.
    #[serde(
        default,
        deserialize_with = "placement_ids",
        serialize_with = "save_placement",
        skip_serializing_if = "Option::is_none"
    )]
    pub placement_expiry: Option<(I, i64)>,
    #[serde(default)]
    pub last_absence_ms: i64,
    #[serde(default)]
    pub placement_blocked_until: i64,
    pub last_rebuild: i64,
    /// This action cannot yet have reached the transport. Cleared and committed
    /// immediately before the first HTTP poll. Never store signed bytes.
    #[serde(
        default,
        deserialize_with = "preparing_ids",
        serialize_with = "save_preparing"
    )]
    pub preparing: Option<I>,
    pub history: Vec<Candle>,
    pub checkpoint: String,
    pub alarm: Option<String>,
    pub expected_cash: D,
    pub expected_hype: D,
}
/// One reconciliation pass per proof. Only an unchanged writer may install
/// the projected ledger after the account and order snapshot has arrived.
pub struct CheckedAudit {
    before: Ledger,
    after: Ledger,
    changes: Reconciled,
    deadlines: std::collections::BTreeMap<String, i64>,
}
fn changed(before: &Ledger, after: &Ledger) -> bool {
    before.cash() != after.cash()
        || before.hype() != after.hype()
        || before.active().count() != after.active().count()
}
impl CheckedAudit {
    pub fn new(
        before: Ledger,
        m: &Market,
        e: &Evidence,
        deadlines: std::collections::BTreeMap<String, i64>,
        observed: i64,
    ) -> Result<Self, Risk> {
        let mut after = before.clone();
        let changes = reconcile_known(&mut after, m, e, &[])?;
        Session::reopen_expired(&mut after, &deadlines, e, observed)?;
        Ok(Self {
            before,
            after,
            changes,
            deadlines,
        })
    }
    pub fn ledger(&self) -> &Ledger {
        &self.after
    }
    pub fn inventory_changed(&self) -> bool {
        changed(&self.before, &self.after)
    }
}
impl<I: SubmissionIds, Q> ExecutionState<I, Q>
where
    Q: Copy + Into<QuotePurpose> + From<Purpose> + TryFrom<QuotePurpose>,
    Target: From<Due<Q>>,
{
    fn quote_queue(targets: Vec<Target>) -> Result<VecDeque<Due<Q>>, Risk> {
        targets
            .into_iter()
            .map(|t| {
                let kind = Q::try_from(t.purpose).map_err(|_| Risk::Protected)?;
                Ok(t.map_purpose(kind))
            })
            .collect()
    }
    pub fn new(authority: Authority, ledger: Ledger, now: i64) -> Self {
        Self {
            authority,
            ledger,
            circuit: Circuit::default(),
            nonce: Nonce::default(),
            started: now,
            last_sync: 0,
            reset: true,
            queue: VecDeque::new(),
            withdrawals: Vec::new(),
            backoff: Default::default(),
            cancel_deadlines: Default::default(),
            placement_expiry: None,
            last_absence_ms: 0,
            placement_blocked_until: 0,
            last_rebuild: 0,
            preparing: None,
            history: vec![],
            checkpoint: String::new(),
            alarm: None,
            expected_cash: D::ZERO,
            expected_hype: D::ZERO,
        }
    }
    /// Only invoked after the V3 binding is active. Old exchange orders
    /// retain their identity and reservations until the venue confirms closure.
    pub fn activate_range(&mut self) -> Result<(), Risk> {
        if self.authority.binding().strategy_version() != crate::range::VERSION
            || self.ledger.range().is_some()
            || self.preparing.is_some()
            || self.ledger.active().any(Order::pending)
            || !self.backoff.is_empty()
            || self.history.last().map(Candle::close_ms) != Some(self.ledger.last_close())
        {
            return Err(Risk::Protected);
        }
        let grid = crate::range::RangeGrid::build(&self.history)?;
        self.last_rebuild = grid.built();
        self.ledger.begin_range(grid);
        self.circuit = Circuit::default();
        self.queue_risk(true);
        self.authority.reconnect();
        Ok(())
    }
    /// Queue the previous generation for owned-order cancellation. Planning
    /// cannot sample the new opening budget until the last terminal receipt.
    pub fn activate_carry(&mut self, target: &Binding, now: i64) -> Result<(), Risk> {
        self.check_strategy()?;
        if self.ledger.range().is_none()
            || self.ledger.carry_active()
            || self.preparing.is_some()
            || self.ledger.active().any(Order::pending)
            || !self.backoff.is_empty()
            || self.last_sync == 0
            || self.history.last().map(Candle::close_ms) != Some(self.ledger.last_close())
        {
            return Err(Risk::Protected);
        }
        self.authority
            .adopt_carry(target, now)
            .map_err(|_| Risk::Protected)?;
        self.ledger.arm_carry();
        self.queue_risk(true);
        self.authority.reconnect();
        self.check_strategy()
    }
    pub fn check_strategy(&self) -> Result<(), Risk> {
        let range = self.ledger.range();
        self.ledger.check_carry()?;
        let version = self.authority.binding().strategy_version();
        let carry = version == crate::carry::VERSION;
        if carry != self.ledger.carry_active()
            || (carry || version == crate::range::VERSION) != range.is_some()
            || range.is_some_and(|g| {
                !g.valid(self.ledger.last_close())
                    || g.built() != self.last_rebuild
                    || self.ledger.direction() != 0
                    || self.circuit.active.is_some()
                    || self.ledger.halted()
            })
        {
            return Err(Risk::Protected);
        }
        Ok(())
    }
    pub fn recover_preparation(&mut self) -> Result<(), Risk> {
        self.check_strategy()?;
        self.ledger.lock_reserve();
        self.ledger.invalidate_carry();
        self.reset |= self.ledger.carry_capital().is_none()
            || !self.queue.is_empty()
            || self.preparing.is_some();
        self.queue.clear();
        for o in self
            .ledger
            .active()
            .filter(|o| self.ledger.range().is_none() && o.side == Side::Buy)
        {
            if !self.withdrawals.contains(&o.id) {
                self.withdrawals.push(o.id.clone());
            }
        }
        let Some(ids) = self.preparing.take() else {
            return Ok(());
        };
        for id in ids.ids() {
            match self.ledger.order(id).ok_or(Risk::Ownership)?.phase {
                Phase::Unknown => self.ledger.rejected(id)?,
                Phase::Cancelling => self.ledger.undo_cancel(id)?,
                _ => return Err(Risk::Conflict),
            }
            self.backoff.remove(id);
            self.clear_placement(id);
            self.cancel_deadlines.remove(id);
        }
        self.queue_risk(false);
        self.authority.reconnect();
        self.alarm = Some("interrupted_before_send".into());
        Ok(())
    }
    pub fn model(&self, m: &Market) -> Result<Model, Risk> {
        if self.history.is_empty() && self.ledger.last_close() == 0 && self.checkpoint.is_empty() {
            return Ok(Model::new(&m.coin));
        }
        Model::restore(
            &m.coin,
            self.checkpoint.as_bytes(),
            &self.history,
            self.ledger.last_close(),
        )
        .map_err(|_| Risk::Facts)
    }
    /// Apply only the latest event as actionable. Older replays may tighten
    /// protection but must not replay a spent release or send an old grid.
    pub fn sync(&mut self, model: &mut Model, bars: &[Candle], now: i64) -> Result<(), Risk> {
        let end = bars.last().ok_or(Risk::Facts)?.close_ms();
        if end != now / BAR_MS * BAR_MS || bars.windows(2).any(|w| w[0].close_ms() != w[1].start) {
            return Err(Risk::Stale);
        }
        let previous = self.ledger.last_close();
        let start = if previous == 0 {
            bars.len().checked_sub(CHECKPOINT_BARS).ok_or(Risk::Facts)?
        } else {
            if end < previous {
                return Err(Risk::Stale);
            }
            if end - previous > MAX_CHECKPOINT_AGE_MS {
                // After a long outage, independently verify the entire checkpoint window.
                if self.history.len() != CHECKPOINT_BARS || !bars.starts_with(&self.history) {
                    return Err(Risk::Stale);
                }
                *model = Model::restore(
                    &self.history[0].market,
                    self.checkpoint.as_bytes(),
                    &bars[..CHECKPOINT_BARS],
                    previous,
                )
                .map_err(|_| Risk::Conflict)?;
                self.authority.reconnect();
                self.queue_risk(true);
            }
            let idx = bars
                .iter()
                .position(|b| b.close_ms() == previous)
                .ok_or(Risk::Facts)?;
            if bars[..=idx]
                .iter()
                .rev()
                .zip(model.history().iter().rev())
                .any(|(a, b)| a != b)
            {
                return Err(Risk::Conflict);
            }
            idx + 1
        };
        for b in &bars[start..] {
            let at = b.close_ms();
            let prior = if self.ledger.range().is_none()
                && at % HOUR_MS == 0
                && model.history().len() >= WARMUP
            {
                Some(model.crash_reference().map_err(|_| Risk::Facts)?)
            } else {
                None
            };
            let Some(s) = model.push(b.clone(), now).map_err(|_| Risk::Facts)? else {
                continue;
            };
            if self.ledger.range().is_some() {
                self.ledger.observe(&s, false, false)?;
                self.queue.retain(
                    |q| !matches!(q.purpose.into(),QuotePurpose::Carry{dip,..} if dip>D::ZERO),
                );
                let fresh = at == end
                    && now - at <= MAX_SIGNAL_DELAY_MS
                    && previous != 0
                    && end - previous == BAR_MS;
                let prior_rally = self.ledger.breakout_active();
                let rebuilt = self.ledger.advance_range(model.history(), fresh)?;
                if rebuilt {
                    self.last_rebuild = at;
                }
                if rebuilt || prior_rally != self.ledger.breakout_active() {
                    self.queue.clear();
                    self.reset = true;
                }
                continue;
            }
            if let Some(r) = prior {
                self.circuit
                    .closed(&r, b.close, at)
                    .map_err(|_| Risk::Facts)?;
            }
            let crash = self.circuit.active.is_some();
            self.ledger.set_crash(crash);
            self.ledger.observe(
                &s,
                at == end
                    && now - at <= MAX_SIGNAL_DELAY_MS
                    && previous != 0
                    && end - previous == BAR_MS,
                crash,
            )?;
            if s.rebuild {
                self.last_rebuild = at;
            }
            if s.rebuild || s.side != 0 || crash {
                self.queue.clear();
                self.reset = true;
            }
        }
        self.history = model.history().iter().cloned().collect();
        self.checkpoint = String::from_utf8(model.checkpoint().map_err(|_| Risk::Facts)?)
            .map_err(|_| Risk::Facts)?;
        Ok(())
    }
    pub fn mark(&mut self, model: &Model, book: Book, reconciled: bool) -> Result<bool, Risk> {
        if self.ledger.range().is_some() {
            book.mid()?;
            return Ok(false);
        }
        let before = self.circuit.active;
        let readout = self
            .circuit
            .book(
                &model.crash_reference().map_err(|_| Risk::Facts)?,
                book.mid()?,
                book.at,
                reconciled,
            )
            .map_err(|_| Risk::Stale)?;
        let active = self.circuit.active.is_some();
        self.ledger.set_crash(active);
        if active || before.is_some() != active {
            self.queue.clear();
            self.reset = true;
        }
        Ok(before != self.circuit.active || readout.trigger.is_some())
    }
    pub fn clear_placement(&mut self, id: &str) {
        self.retain_placements(|_, k| k != id)
    }
    fn retain_placements(&mut self, keep: impl Fn(&Ledger, &str) -> bool) {
        if let Some((keys, _)) = &mut self.placement_expiry
            && !keys.retain_ids(|k| keep(&self.ledger, k))
        {
            self.placement_expiry = None;
        }
    }

    pub fn expired_placement(&self, low: i64) -> Option<&Order> {
        self.expired_placements(low).into_iter().next()
    }

    pub fn expired_placements(&self, low: i64) -> Vec<&Order> {
        let last = self.nonce.last_reservation();
        let Some(bound) = last.checked_add(SUBMISSION_TTL_MS) else {
            return Vec::new();
        };
        if self.preparing.is_some() || self.last_sync <= 0 {
            return Vec::new();
        }
        let mut expired = Vec::new();
        for order in self.ledger.active().filter(|o| o.phase == Phase::Unknown) {
            if !order.unacknowledged()
                || !self.backoff.contains_key(&order.id)
                || self.cancel_deadlines.contains_key(&order.id)
                || last < order.created
            {
                return Vec::new();
            }
            let deadline = match &self.placement_expiry {
                Some((ids, until))
                    if ids.ids().contains(&order.id)
                        && *until > order.created
                        && *until <= bound =>
                {
                    *until
                }
                // Old pre-expiry checkpoints could only contain one placement.
                None if expired.is_empty() => bound,
                _ => return Vec::new(),
            };
            if low.saturating_sub(deadline) <= 30_000 {
                return Vec::new();
            }
            expired.push(order);
        }
        expired
    }

    pub fn probe(&mut self, now: i64) -> Result<bool, Risk> {
        let mut due = self.backoff.is_empty();
        for b in self.backoff.values_mut() {
            if !matches!(b.poll(now).map_err(|_| Risk::Stale)?, Probe::WaitUntil(_)) {
                due = true;
            }
            if b.exhausted() {
                self.alarm = Some("unknown_order_exhausted".into());
            }
        }
        Ok(due)
    }
    /// Only after a complete post-expiry status and fill comparison. Snapshot
    /// parsing must independently confirm that the same oid is still resting.
    pub fn reopen_expired(
        ledger: &mut Ledger,
        deadlines: &std::collections::BTreeMap<String, i64>,
        evidence: &Evidence,
        observed: i64,
    ) -> Result<(), Risk> {
        for s in &evidence.statuses {
            if s.state == crate::evidence::OrderState::Open
                && let Some(id) = &s.order.cloid
                && deadlines.get(id).is_some_and(|t| *t < observed)
                && ledger.order(id).is_some_and(|o| {
                    o.phase == Phase::Cancelling
                        && o.oid == Some(s.order.oid)
                        && o.remaining() == s.order.remaining
                })
            {
                ledger.undo_cancel(id)?;
            }
        }
        Ok(())
    }
    pub fn audit(&mut self, m: &Market, evidence: &Evidence) -> Result<(), Risk> {
        self.audit_partial(m, evidence, &[])
    }
    pub fn audit_partial(
        &mut self,
        m: &Market,
        evidence: &Evidence,
        missing: &[String],
    ) -> Result<(), Risk> {
        self.authority.reconnect();
        let before = self.ledger.clone();
        let changes = reconcile_known(&mut self.ledger, m, evidence, missing)?;
        self.finish_audit(&before, changes);
        Ok(())
    }
    pub fn apply_audit(&mut self, proof: CheckedAudit) -> Result<(), Risk> {
        self.authority.reconnect();
        if self.ledger != proof.before || self.cancel_deadlines != proof.deadlines {
            return Err(Risk::Stale);
        }
        self.ledger = proof.after;
        self.finish_audit(&proof.before, proof.changes);
        Ok(())
    }
    fn finish_audit(&mut self, before: &Ledger, reconciled: Reconciled) {
        self.retain_placements(|ledger, id| ledger.order(id).is_some_and(Order::unacknowledged));
        if reconciled.rejected_pause {
            self.pause_rejected();
        }
        // Late trades change actual lots and cash, but pre-rebuild obligations expired.
        self.ledger.expire_obligations(self.last_rebuild);
        self.backoff
            .retain(|id, _| self.ledger.order(id).is_some_and(Order::pending));
        self.cancel_deadlines
            .retain(|id, _| self.ledger.order(id).is_some_and(Order::pending));
        if self.last_sync != 0 {
            self.expected_cash += self.ledger.cash() - before.cash();
            self.expected_hype += self.ledger.hype() - before.hype();
        }
        if self.ledger.range().is_some() {
            if changed(before, &self.ledger) {
                self.queue.clear();
                self.reset = true;
            }
        } else if !self.reset && !self.ledger.halted() && self.ledger.direction() == 0 {
            self.queue.extend(reconciled.due.into_iter().map(|d| {
                let kind = d.purpose.into();
                d.map_purpose(kind)
            }));
        }
    }
    /// Explicit out-of-band reconciliation. Never assign external money to the strategy.
    pub fn accept_external(&mut self, snap: &Snapshot, totals: (D, D)) -> Result<bool, Risk> {
        if self.authority.intent() != crate::authority::Intent::Paused
            || self.ledger.active().next().is_some()
            || !self.backoff.is_empty()
            || self.last_sync == 0
            || !snap.open.is_empty()
            || totals != (snap.account.total_cash, snap.account.total_hype)
        {
            return Ok(false);
        }
        self.ledger.available(&snap.account)?;
        (self.expected_cash, self.expected_hype) = totals;
        self.authority.reconnect();
        Ok(true)
    }
    pub fn confirm(&mut self, snap: &Snapshot, now: i64) -> Result<(), Risk> {
        self.authority.reconnect();
        let a = &snap.account;
        if snap.fees.maker.abs() > self.ledger.limits().fee
            || ((a.manual_sells > D::ZERO || a.manual_buys > D::ZERO)
                && snap.fees.taker.abs() > self.ledger.limits().fee)
            || self.ledger.active().any(Order::pending)
        {
            return Err(Risk::Uncertain);
        }
        let available = self.ledger.available(a)?;
        if available.gap > D::ZERO
            && !self
                .ledger
                .active()
                .any(|o| o.side == Side::Buy && self.ledger.buy_funded(o, &available))
        {
            // Retire outer bids first. Never count a cancellation as released cash.
            let mut bids = self
                .ledger
                .active()
                .filter(|o| o.side == Side::Buy)
                .collect::<Vec<_>>();
            bids.sort_by_key(|o| o.price);
            let mut gap = available.gap;
            for o in bids {
                if !self.withdrawals.contains(&o.id) {
                    self.withdrawals.push(o.id.clone())
                }
                gap -= o.remaining() * o.price * (D::ONE + self.ledger.limits().fee);
                if gap <= D::ZERO {
                    break;
                }
            }
            self.queue.retain(|d| d.side != Side::Buy);
        }
        if self.last_sync == 0 {
            if self.ledger.active().next().is_some() || self.ledger.fills().next().is_some() {
                return Err(Risk::Facts);
            }
            self.expected_cash = a.total_cash;
            self.expected_hype = a.total_hype;
        }
        if now < self.last_sync
            || self.expected_cash != a.total_cash
            || self.expected_hype != a.total_hype
        {
            return Err(Risk::Facts);
        }
        self.last_sync = now;
        if self.alarm.as_deref() != Some("rejected_review")
            || self.authority.intent() != crate::authority::Intent::Paused
        {
            self.alarm = None;
        }
        self.backoff.clear();
        self.placement_expiry = None;
        self.cancel_deadlines.clear();
        self.authority.reconciled();
        Ok(())
    }
    pub fn access(&mut self, binding: &Binding, now: i64, fresh: bool) -> Access {
        self.authority.check(
            binding,
            now,
            Checks {
                exclusive: true,
                market_fresh: fresh
                    && self.ledger.last_close() == now / BAR_MS * BAR_MS
                    && self.last_sync > 0
                    && (0..=10_000).contains(&(now - self.last_sync)),
                outcomes_known: !self.ledger.active().any(Order::pending)
                    && self.backoff.is_empty(),
            },
        )
    }
    pub fn queue_risk(&mut self, all: bool) {
        self.withdrawals.retain(|id| {
            self.ledger
                .order(id)
                .is_some_and(|o| o.phase != Phase::Closed)
        });
        for o in self.ledger.active() {
            if (all || should_cancel(o, self.ledger.direction(), self.ledger.halted(), false))
                && !self.withdrawals.contains(&o.id)
            {
                self.withdrawals.push(o.id.clone());
            }
        }
        if all {
            self.ledger.invalidate_carry();
            self.reset = true;
            self.queue.clear();
        }
    }
    /// Called between a normal successful audit and retargeting. Never
    /// interrupt an unresolved submission or a dedicated dip allocation.
    pub fn switch_policy(
        &mut self,
        policy: crate::carry::Policy,
        access: Access,
    ) -> Result<bool, Risk> {
        if access != Access::Trading
            || self.ledger.active().any(Order::pending)
            || !self.backoff.is_empty()
            || self.preparing.is_some()
            || !self.withdrawals.is_empty()
            || self.placement_expiry.is_some()
            || !self.cancel_deadlines.is_empty()
            || self.queue.iter().any(
                |q| matches!(q.purpose.into(),QuotePurpose::Carry { dip, .. } if dip > D::ZERO),
            )
        {
            return Ok(false);
        }
        self.check_strategy()?;
        let mut next = self.ledger.clone();
        if !next.switch_carry(policy)? {
            return Ok(false);
        }
        if next.continuous() != self.ledger.continuous() {
            if next.carry_capital().is_none() {
                return Ok(false);
            }
            next.change_estimator(&self.history)?;
            next.check_carry()?;
            self.last_rebuild = next.last_close();
        }
        self.ledger = next;
        self.queue.clear();
        self.reset = true;
        Ok(true)
    }

    /// Compare the new targets on a hypothetical fully cancelled account. None
    /// of those funds become spendable until terminal evidence arrives.
    pub fn retarget(
        &mut self,
        m: &Market,
        model: &Model,
        snap: &Snapshot,
        book: Book,
    ) -> Result<(), Risk> {
        if !self.reset
            || self.ledger.direction() != 0
            || self.ledger.halted()
            || !self.withdrawals.is_empty()
        {
            return Ok(());
        }
        let s = model.signal().ok_or(Risk::Facts)?;
        self.check_strategy()?;
        if self.ledger.range().is_none() && !s.established {
            return Ok(());
        }
        if self.ledger.carry_active() && self.ledger.carry_capital().is_none() {
            if self.ledger.active().next().is_some() {
                self.queue_risk(true);
                return Ok(());
            }
            let grid = crate::range::RangeGrid::build(&self.history)?;
            if grid.built() != self.ledger.last_close() || grid.built() != s.close_ms {
                return Err(Risk::Stale);
            }
            self.ledger.start_carry(s.close)?;
            self.ledger.begin_range(grid);
            self.last_rebuild = grid.built();
        }
        let mut freed = self.ledger.clone();
        let mut account = snap.account.clone();
        for o in self.ledger.active() {
            let oid = o.oid.ok_or(Risk::Ownership)?;
            if o.phase != Phase::Open || !account.reported.contains(&oid) {
                return Err(Risk::Uncertain);
            }
            match o.side {
                Side::Buy => account.free_cash += o.remaining() * o.price,
                Side::Sell => account.free_hype += o.remaining(),
            }
            freed.terminal(&o.id, oid, o.filled)?;
        }
        account.reported.clear();
        let targets = if self.ledger.carry_active() {
            if m.sz_decimals != 2
                || s.close_ms != self.ledger.last_close()
                || book.at < s.close_ms
                || book.at - s.close_ms >= BAR_MS
            {
                return Err(Risk::Stale);
            }
            book.mid()?;
            self.ledger
                .carry_targets(s.close, book.at, freed.available(&account)?.room)?
        } else {
            freed.replacement(m, &account, book, s)?
        };
        if self.ledger.carry_active() {
            self.ledger.rebind_carry(&targets);
        }
        let (targets, cancel) = crate::planner::diff_orders(self.ledger.active(), targets);
        for o in cancel {
            self.withdrawals.push(o.id.clone());
        }
        if self.withdrawals.is_empty() {
            self.ledger.approve_targets(&targets);
            self.queue = Self::quote_queue(targets)?;
            self.reset = false;
        }
        Ok(())
    }
    /// Called only for a local failure before submit is polled. Restore consumed
    /// obligations unless new signals invalidated that generation while signing.
    pub fn unsent(
        &mut self,
        p: &Pending,
        before: &Ledger,
        queue: VecDeque<Due<Q>>,
    ) -> Result<(), Risk> {
        self.unsent_batch(&p.to_batch(), before, queue)
    }
    pub fn unsent_batch(
        &mut self,
        p: &BatchPending,
        before: &Ledger,
        queue: VecDeque<Due<Q>>,
    ) -> Result<(), Risk> {
        for id in &p.ids {
            match p.action {
                Action::Cancel(_) => self.ledger.undo_cancel(id)?,
                Action::Place(_) => self.ledger.rejected(id)?,
            }
            self.clear_placement(id);
            self.backoff.remove(id);
            self.cancel_deadlines.remove(id);
        }
        if matches!(p.action, Action::Place(_)) {
            if !self.reset && before.last_close() == self.ledger.last_close() {
                self.ledger.restore_obligations(before);
                self.queue = queue;
            } else {
                self.reset = true;
            }
        }
        self.authority.reconnect();
        Ok(())
    }
    pub fn cancellation(&self, access: Access) -> Option<Order> {
        self.cancellations(access).next().cloned()
    }
    pub fn cancellations(&self, access: Access) -> impl Iterator<Item = &Order> {
        self.ledger.active().filter(move |o| {
            !matches!(access, Access::ReadOnly(_))
                && o.phase == Phase::Open
                && (self.withdrawals.contains(&o.id)
                    || matches!(access, Access::CancelOnly(_))
                    || should_cancel(
                        o,
                        self.ledger.direction(),
                        self.ledger.halted(),
                        self.reset && self.withdrawals.is_empty(),
                    ))
        })
    }
    pub fn cancel(
        &mut self,
        m: &Market,
        account: &str,
        id: &str,
        observed: &crate::evidence::OpenOrder,
    ) -> Result<Action, Risk> {
        let o = self.ledger.order(id).ok_or(Risk::Ownership)?;
        let local = OrderIdentity {
            account,
            network: m.network,
            asset: m.asset,
            oid: o.oid.ok_or(Risk::Ownership)?,
            cloid: id,
            side: o.side,
        };
        let open = OrderIdentity {
            account,
            network: m.network,
            asset: m.asset,
            oid: observed.oid,
            cloid: observed.cloid.as_deref().ok_or(Risk::Ownership)?,
            side: observed.side,
        };
        if observed.price != o.price || observed.qty != o.qty {
            return Err(Risk::Ownership);
        }
        let action = m
            .cancel_owned(account, local, open)
            .map_err(|_| Risk::Ownership)?;
        self.ledger.cancel(id, observed.oid)?;
        Ok(Action::Cancel(action))
    }
    /// A batch contains only independently identified open orders. Stage the
    /// changes locally so a bad last member cannot strand an earlier cancel.
    pub fn cancel_batch(
        &mut self,
        m: &Market,
        account: &str,
        orders: &[crate::evidence::OpenOrder],
    ) -> Result<(Vec<String>, Action), Risk> {
        if !(1..=I::CAPACITY).contains(&orders.len()) {
            return Err(Risk::Limits);
        }
        let before = self.ledger.clone();
        let result = (|| {
            let mut ids = Vec::with_capacity(orders.len());
            let mut action: Option<Action> = None;
            for row in orders {
                let id = row.cloid.as_ref().ok_or(Risk::Ownership)?;
                let item = self.cancel(m, account, id, row)?;
                if let Some(a) = &mut action {
                    a.append(item)?;
                } else {
                    action = Some(item);
                }
                ids.push(id.clone());
            }
            Ok((ids, action.ok_or(Risk::Facts)?))
        })();
        if result.is_err() {
            self.ledger = before;
        }
        result
    }

    pub fn place(
        &mut self,
        m: &Market,
        model: &Model,
        snap: &Snapshot,
        book: Book,
    ) -> Result<Option<(String, Action)>, Risk> {
        Ok(self
            .place_batch(m, model, snap, book, 1)?
            .map(|(mut ids, a)| (ids.remove(0), a)))
    }

    pub fn place_batch(
        &mut self,
        m: &Market,
        model: &Model,
        snap: &Snapshot,
        book: Book,
        capacity: u64,
    ) -> Result<Option<(Vec<String>, Action)>, Risk> {
        if capacity == 0 {
            return Ok(None);
        }
        let before = self.ledger.clone();
        let queue = self.queue.clone();
        let reset = self.reset;
        let generation = self.last_rebuild;
        let result = (|| {
            let Some((first, mut action)) = self.prepare_place(m, model, snap, book, true)? else {
                return Ok(None);
            };
            let mut ids = vec![first];
            while ids.len() < capacity.min(I::CAPACITY as u64) as usize && !self.queue.is_empty() {
                let Some((id, next)) = self.prepare_place(m, model, snap, book, false)? else {
                    break;
                };
                action.append(next)?;
                ids.push(id);
            }
            self.ledger
                .dispatch_group(ids.iter().map(String::as_str), &snap.account)?;
            Ok(Some((ids, action)))
        })();
        if result.is_err() {
            self.ledger = before;
            self.queue = queue;
            self.reset = reset;
            self.last_rebuild = generation;
        }
        result
    }

    /// All queue entries are re-priced or revalidated against the latest book.
    fn prepare_place(
        &mut self,
        m: &Market,
        model: &Model,
        snap: &Snapshot,
        book: Book,
        allow_pair: bool,
    ) -> Result<Option<(String, Action)>, Risk> {
        if self.ledger.halted() || self.ledger.direction() != 0 {
            return Ok(None);
        }
        let signal = model.signal().ok_or(Risk::Facts)?;
        self.check_strategy()?;
        let range = self.ledger.range();
        if (range.is_none() && !signal.established) || signal.close_ms != self.ledger.last_close() {
            return Err(Risk::Stale);
        }
        if self.reset {
            if self.ledger.active().next().is_some() {
                return Err(Risk::Uncertain);
            }
            if self.ledger.carry_active() {
                self.retarget(m, model, snap, book)?;
                if self.reset {
                    return Err(Risk::Uncertain);
                }
            } else {
                self.queue =
                    Self::quote_queue(self.ledger.replacement(m, &snap.account, book, signal)?)?;
                self.reset = false;
            }
        }
        let bounds = book.bounds(&self.ledger);
        let mut prepared = None;
        while let Some(mut due) = self.queue.pop_front() {
            if due.price < bounds.min_price
                || due.price > bounds.max_price
                || (range.is_none() && due.side == Side::Sell && due.price <= signal.close)
                || snap.open.iter().any(|o| o.price == due.price)
            {
                continue;
            }
            due.time = book.at;
            match self.ledger.prepare(m, &snap.account, bounds, due) {
                Ok(id) => {
                    prepared = Some(id);
                    break;
                }
                Err(Risk::Quote | Risk::Cost | Risk::Funds) => continue,
                Err(e) => return Err(e),
            }
        }
        if allow_pair && range.is_none() && prepared.is_none() {
            for side in [Side::Sell, Side::Buy] {
                prepared = self
                    .ledger
                    .prepare_pair(m, &snap.account, book, signal, side)?;
                if prepared.is_some() {
                    break;
                }
            }
        }
        let Some(id) = prepared else { return Ok(None) };
        let order = self.ledger.order(&id).ok_or(Risk::Ownership)?;
        let action = m
            .alo_order(order.side, order.price, order.qty, &id, bounds)
            .map_err(|_| Risk::Quote)?;
        Ok(Some((id, Action::Place(action))))
    }
    pub fn reserve(
        &mut self,
        id: String,
        action: Action,
        now: i64,
        until: i64,
    ) -> Result<Pending, Risk> {
        let batch = self.reserve_batch(vec![id.clone()], action, now, until)?;
        Ok(Pending {
            action: batch.action,
            id,
            nonce: batch.nonce,
            deadline: batch.deadline,
        })
    }
    pub fn reserve_batch(
        &mut self,
        ids: Vec<String>,
        action: Action,
        now: i64,
        until: i64,
    ) -> Result<BatchPending, Risk> {
        if ids.len() != action.count() || ids.len() > I::CAPACITY {
            return Err(Risk::Conflict);
        }
        let members = I::from_ids(ids.clone())?;
        if self.preparing.is_some()
            || ids.iter().any(|id| self.backoff.contains_key(id))
            || (matches!(action, Action::Place(_)) && self.placement_expiry.is_some())
        {
            return Err(Risk::Uncertain);
        }
        let deadline = until.min(now.saturating_add(SUBMISSION_TTL_MS));
        if deadline <= now {
            return Err(Risk::Stale);
        }
        let nonce = self.nonce.reserve(now).map_err(|_| Risk::Stale)?;
        for id in &ids {
            self.backoff
                .insert(id.clone(), Backoff::unknown(now).map_err(|_| Risk::Stale)?);
            if matches!(action, Action::Cancel(_)) {
                self.cancel_deadlines.insert(id.clone(), deadline);
            }
        }
        if matches!(action, Action::Place(_)) {
            self.placement_expiry = Some((members, deadline));
        }
        Ok(BatchPending {
            action,
            ids,
            nonce,
            deadline,
        })
    }
    pub fn confirm_open_cancels(&mut self, e: &Evidence, observed: i64) -> Result<(), Risk> {
        Self::reopen_expired(&mut self.ledger, &self.cancel_deadlines, e, observed)?;
        self.cancel_deadlines
            .retain(|id, _| self.ledger.order(id).is_some_and(Order::pending));
        self.backoff
            .retain(|id, _| self.ledger.order(id).is_some_and(Order::pending));
        Ok(())
    }
    pub fn restore_rejected(&mut self, before: &Ledger, queue: VecDeque<Due<Q>>) {
        self.ledger.restore_obligations(before);
        self.queue = queue;
    }
    fn pause_rejected(&mut self) {
        self.authority.pause();
        self.queue_risk(true);
        self.alarm = Some("rejected_review".into());
    }
    pub fn outcome(&mut self, p: &Pending, result: Outcome) -> Result<(), Risk> {
        self.outcomes(&p.to_batch(), &[result])
    }

    /// Apply evidence per client ID. A transport failure, missing slot or
    /// ambiguous ID keeps the reservation, even if its siblings succeeded.
    pub fn outcomes(&mut self, p: &BatchPending, results: &[Outcome]) -> Result<(), Risk> {
        let aligned = results.len() == p.ids.len() && p.ids.len() == p.action.count();
        let mut pause = false;
        let mut rejected = false;
        let mut unknown = false;
        for (i, id) in p.ids.iter().enumerate() {
            let outcome = if aligned {
                results[i]
            } else {
                Outcome::Unknown
            };
            match (&p.action, outcome) {
                (Action::Place(_), Outcome::Resting(oid) | Outcome::Filled(oid)) => {
                    if self.ledger.ack(id, oid).is_err() {
                        unknown = true;
                        continue;
                    }
                    if matches!(outcome, Outcome::Filled(_)) {
                        let qty = self.ledger.order(id).ok_or(Risk::Ownership)?.qty;
                        self.ledger.terminal(id, oid, qty)?;
                        self.authority.reconnect();
                    }
                }
                (Action::Place(_), Outcome::Rejected | Outcome::RejectedPause) => {
                    self.ledger.rejected(id)?;
                    pause |= outcome == Outcome::RejectedPause;
                    rejected = true;
                }
                (Action::Cancel(_), Outcome::Canceled) => self.authority.reconnect(),
                _ => {
                    unknown = true;
                    continue;
                }
            }
            self.clear_placement(id);
            self.backoff.remove(id);
        }
        if pause {
            self.pause_rejected();
        } else if rejected {
            self.alarm = Some("rejected_recheck_book".into());
            if self.ledger.range().is_some() || p.ids.len() > 1 {
                self.reset = true;
                self.queue.clear();
            }
        }
        if unknown {
            if !pause {
                self.alarm = Some("outcome_unknown".into());
            }
            self.authority.reconnect();
        }
        Ok(())
    }
}
