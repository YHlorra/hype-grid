//! Single-writer execution state. The caller must commit each transition before
//! exposing its output to the signer or transport. No credentials in this module.
use crate::{
    BAR_MS, CHECKPOINT_BARS, HOUR_MS, MAX_CHECKPOINT_AGE_MS, WARMUP,
    authority::{Access, Authority, Backoff, Binding, Checks, Nonce, Probe},
    candle::Candle,
    crash::Circuit,
    ledger::{Due, Ledger, Order, Phase, Risk},
    market::{AloOrder, Market, OrderIdentity, OwnedCancel, Side},
    planner::{Book, should_cancel},
    reconcile::{Evidence, reconcile},
    signal::Model,
    venue::{Outcome, Snapshot},
};
use rust_decimal::Decimal as D;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

const SUBMISSION_TTL_MS: i64 = 9_000;
const MAX_SIGNAL_DELAY_MS: i64 = 5_000;

#[derive(Serialize)]
#[serde(untagged)]
pub enum Action {
    Place(AloOrder),
    Cancel(OwnedCancel),
}

pub struct Pending {
    pub action: Action,
    pub id: String,
    pub nonce: u64,
    pub deadline: i64,
}
#[derive(Serialize, Deserialize)]
pub struct Session {
    pub authority: Authority,
    pub ledger: Ledger,
    pub circuit: Circuit,
    pub nonce: Nonce,
    pub started: i64,
    pub last_sync: i64,
    pub reset: bool,
    pub queue: VecDeque<Due>,
    /// Durable risk work, not authority to cancel. Re-prove ownership at dispatch.
    pub withdrawals: Vec<String>,
    pub backoff: std::collections::BTreeMap<String, Backoff>,
    pub cancel_deadlines: std::collections::BTreeMap<String, i64>,
    // One placement at a time. Cancel requests have their own independent deadlines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement_expiry: Option<(String, i64)>,
    #[serde(default)]
    pub last_absence_ms: i64,
    #[serde(default)]
    pub placement_blocked_until: i64,
    pub last_rebuild: i64,
    /// This action cannot yet have reached the transport. Cleared and committed
    /// immediately before the first HTTP poll. Never store signed bytes.
    pub preparing: Option<String>,
    pub history: Vec<Candle>,
    pub checkpoint: String,
    pub alarm: Option<String>,
    pub expected_cash: D,
    pub expected_hype: D,
}
impl Session {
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
    pub fn recover_preparation(&mut self) -> Result<(), Risk> {
        self.ledger.lock_reserve();
        self.reset = true;
        self.queue.clear();
        for o in self.ledger.active().filter(|o| o.side == Side::Buy) {
            if !self.withdrawals.contains(&o.id) {
                self.withdrawals.push(o.id.clone());
            }
        }
        let Some(id) = self.preparing.take() else {
            return Ok(());
        };
        match self.ledger.order(&id).ok_or(Risk::Ownership)?.phase {
            Phase::Unknown => self.ledger.rejected(&id)?,
            Phase::Cancelling => self.ledger.undo_cancel(&id)?,
            _ => return Err(Risk::Conflict),
        }
        self.backoff.remove(&id);
        self.clear_placement(&id);
        self.cancel_deadlines.remove(&id);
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
            let prior = if at % HOUR_MS == 0 && model.history().len() >= WARMUP {
                Some(model.crash_reference().map_err(|_| Risk::Facts)?)
            } else {
                None
            };
            let Some(s) = model.push(b.clone(), now).map_err(|_| Risk::Facts)? else {
                continue;
            };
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
    fn clear_placement(&mut self, id: &str) {
        if self
            .placement_expiry
            .as_ref()
            .is_some_and(|(key, _)| key == id)
        {
            self.placement_expiry = None;
        }
    }

    /// The previous format persisted only the monotonically increasing reservation
    /// clock. Its latest value plus the enforced TTL bounds every earlier submission.
    pub fn expired_placement(&self, low: i64) -> Option<&Order> {
        let mut unknown = self.ledger.active().filter(|o| o.phase == Phase::Unknown);
        let order = unknown.next()?;
        let last = self.nonce.last_reservation();
        if unknown.next().is_some()
            || self.preparing.is_some()
            || self.last_sync <= 0
            || !order.unacknowledged()
            || !self.backoff.contains_key(&order.id)
            || self.cancel_deadlines.contains_key(&order.id)
            || last < order.created
        {
            return None;
        }
        let bound = last.checked_add(SUBMISSION_TTL_MS)?;
        let deadline = match &self.placement_expiry {
            Some((id, until)) if id == &order.id && *until > order.created && *until <= bound => {
                *until
            }
            Some(_) => return None,
            None => bound,
        };
        (low > deadline.checked_add(30_000)?).then_some(order)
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
            if s.state == crate::venue::OrderState::Open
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
        self.authority.reconnect();
        let old_cash = self.ledger.cash();
        let old_hype = self.ledger.hype();
        let reconciled = reconcile(&mut self.ledger, m, evidence)?;
        if reconciled.rejected_pause {
            self.pause_rejected();
        }
        // Late trades change actual lots and cash, but pre-rebuild obligations expired.
        self.ledger.due.retain(|d| d.time >= self.last_rebuild);
        self.backoff
            .retain(|id, _| self.ledger.order(id).is_some_and(Order::pending));
        self.cancel_deadlines
            .retain(|id, _| self.ledger.order(id).is_some_and(Order::pending));
        if self.last_sync != 0 {
            self.expected_cash += self.ledger.cash() - old_cash;
            self.expected_hype += self.ledger.hype() - old_hype;
        }
        if !self.reset && !self.ledger.halted() && self.ledger.direction() == 0 {
            self.queue.extend(reconciled.due);
        }
        Ok(())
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
            self.reset = true;
            self.queue.clear();
        }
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
        if !s.established {
            return Ok(());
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
        let mut targets = freed.grid(m, &account, book, s)?;
        for o in self.ledger.active() {
            if o.filled == D::ZERO
                && let Some(i) = targets.iter().position(|t| {
                    t.price == o.price
                        && t.side == o.side
                        && t.qty == o.qty
                        && t.purpose == o.purpose
                })
            {
                targets.remove(i);
            } else {
                self.withdrawals.push(o.id.clone());
            }
        }
        if self.withdrawals.is_empty() {
            self.queue = targets.into();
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
        queue: VecDeque<Due>,
    ) -> Result<(), Risk> {
        let id = &p.id;
        match p.action {
            Action::Cancel(_) => self.ledger.undo_cancel(id)?,
            Action::Place(_) => {
                self.ledger.rejected(id)?;
                if !self.reset && before.last_close() == self.ledger.last_close() {
                    self.ledger.due = before.obligations().to_vec();
                    self.queue = queue;
                } else {
                    self.reset = true;
                }
            }
        }
        self.clear_placement(&p.id);
        self.backoff.remove(&p.id);
        self.cancel_deadlines.remove(&p.id);
        self.authority.reconnect();
        Ok(())
    }
    pub fn cancellation(&self, access: Access) -> Option<Order> {
        if matches!(access, Access::ReadOnly(_)) {
            return None;
        }
        self.ledger
            .active()
            .find(|o| {
                o.phase == Phase::Open
                    && (self.withdrawals.contains(&o.id)
                        || matches!(access, Access::CancelOnly(_))
                        || should_cancel(
                            o,
                            self.ledger.direction(),
                            self.ledger.halted(),
                            self.reset && self.withdrawals.is_empty(),
                        ))
            })
            .cloned()
    }
    pub fn cancel(
        &mut self,
        m: &Market,
        account: &str,
        id: &str,
        observed: &crate::venue::OpenOrder,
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
    /// All queue entries are re-priced or revalidated against the latest book.
    pub fn place(
        &mut self,
        m: &Market,
        model: &Model,
        snap: &Snapshot,
        book: Book,
    ) -> Result<Option<(String, Action)>, Risk> {
        if self.ledger.halted() || self.ledger.direction() != 0 {
            return Ok(None);
        }
        let signal = model.signal().ok_or(Risk::Facts)?;
        if !signal.established || signal.close_ms != self.ledger.last_close() {
            return Err(Risk::Stale);
        }
        if self.reset {
            if self.ledger.active().next().is_some() {
                return Err(Risk::Uncertain);
            }
            self.queue = self.ledger.grid(m, &snap.account, book, signal)?.into();
            self.reset = false;
        }
        let bounds = book.bounds(&self.ledger);
        let mut prepared = None;
        while let Some(mut due) = self.queue.pop_front() {
            if due.price < bounds.min_price
                || due.price > bounds.max_price
                || (due.side == Side::Sell && due.price <= signal.close)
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
        if prepared.is_none() {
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
        self.ledger.dispatch_checked(&id, &snap.account)?;
        Ok(Some((id, Action::Place(action))))
    }
    pub fn reserve(
        &mut self,
        id: String,
        action: Action,
        now: i64,
        until: i64,
    ) -> Result<Pending, Risk> {
        if self.backoff.contains_key(&id) {
            return Err(Risk::Uncertain);
        }
        let deadline = until.min(now.saturating_add(SUBMISSION_TTL_MS));
        if deadline <= now {
            return Err(Risk::Stale);
        }
        let nonce = self.nonce.reserve(now).map_err(|_| Risk::Stale)?;
        self.backoff
            .insert(id.clone(), Backoff::unknown(now).map_err(|_| Risk::Stale)?);
        if matches!(action, Action::Cancel(_)) {
            self.cancel_deadlines.insert(id.clone(), deadline);
        } else {
            self.placement_expiry = Some((id.clone(), deadline));
        }
        Ok(Pending {
            action,
            id,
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
    pub fn restore_rejected(&mut self, before: &Ledger, queue: VecDeque<Due>) {
        self.ledger.due = before.obligations().to_vec();
        self.queue = queue;
    }
    fn pause_rejected(&mut self) {
        self.authority.pause();
        self.queue_risk(true);
        self.alarm = Some("rejected_review".into());
    }
    pub fn outcome(&mut self, p: &Pending, result: Outcome) -> Result<(), Risk> {
        match (&p.action, result) {
            (Action::Place(_), Outcome::Resting(oid)) => self.ledger.ack(&p.id, oid)?,
            (Action::Place(_), Outcome::Filled(oid)) => {
                // A full-size receipt ends resting, but only trade evidence settles the lots and fees.
                let qty = self.ledger.order(&p.id).ok_or(Risk::Ownership)?.qty;
                self.ledger.ack(&p.id, oid)?;
                self.ledger.terminal(&p.id, oid, qty)?;
                self.authority.reconnect();
            }
            (Action::Place(_), Outcome::RejectedPause) => {
                self.ledger.rejected(&p.id)?;
                self.pause_rejected();
            }
            (Action::Place(_), Outcome::Rejected) => {
                self.ledger.rejected(&p.id)?;
                self.alarm = Some("rejected_recheck_book".into());
            }
            (Action::Cancel(_), Outcome::Canceled) => self.authority.reconnect(),
            _ => {
                self.alarm = Some("outcome_unknown".into());
                self.authority.reconnect();
                return Ok(());
            }
        }
        self.clear_placement(&p.id);
        self.backoff.remove(&p.id);
        if !matches!(p.action, Action::Cancel(_)) {
            self.cancel_deadlines.remove(&p.id);
        }
        Ok(())
    }
}
