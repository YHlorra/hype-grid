//! An explicit missing lookup is a reason to gather more evidence. A timeout,
//! an empty order book or matching balances alone cannot release inventory.
use super::*;
use grid_engine::ledger::Order;
use grid_exchange::venue::VenueError;

const SEPARATION_MS: i64 = 5_000;

pub(super) struct Observation {
    pub(super) at: i64,
    pub(super) account: Account,
}

enum Sample {
    Absent(Observation),
    Recovered(grid_engine::reconcile::Evidence, Vec<String>),
}

impl Driver {
    pub(super) async fn verify_absence(
        &mut self,
        env: &Environment<'_>,
        clock: &Clock,
        revision: u64,
    ) -> Result<()> {
        let orders = self
            .run
            .expired_placements(clock.bounds_ms()?.0)
            .into_iter()
            .cloned()
            .collect::<Vec<_>>();
        if orders.is_empty() {
            return self.inhibit("order_evidence_missing", true);
        }
        self.verified = None;
        self.run.authority.reconnect();
        let mut first = None;
        loop {
            if first.is_some() {
                let delay = sleep(Duration::from_millis(SEPARATION_MS as u64));
                if self.prepare(delay, revision).await?.is_none() {
                    return Ok(());
                }
            }
            if self.account_changed() || self.revision != revision {
                return self.inhibit("absence_unconfirmed", true);
            }
            let ledger = self.run.ledger.clone();
            let started = self.run.started;
            let deadlines = self.run.cancel_deadlines.clone();
            let job = async {
                let found = timeout(
                    Duration::from_secs(10),
                    env.client.check_absences(&ledger, &orders),
                )
                .await
                .map_err(|_| VenueError::Transport)??;
                let missing = orders
                    .iter()
                    .filter(|o| {
                        !found
                            .iter()
                            .any(|s| s.order.cloid.as_deref() == Some(o.id.as_str()))
                    })
                    .map(|o| o.id.clone())
                    .collect::<Vec<_>>();
                let mut candidate = ledger.clone();
                for id in &missing {
                    candidate.rejected(id)?;
                }
                let proof = audit::collect(
                    &env.client,
                    env.market,
                    clock,
                    candidate.clone(),
                    started,
                    deadlines,
                    false,
                )
                .await?;
                if !found.is_empty() || proof.checked.inventory_changed() {
                    return Result::<Sample>::Ok(Sample::Recovered(proof.evidence, missing));
                }
                let a = proof.snapshot.account;
                if !holds_explained(&candidate, &a)
                    || proof.snapshot.fees.maker.abs() > candidate.limits().fee
                    || clock.bounds_ms()?.1 - proof.observed > 10_000
                {
                    return Err(VenueError::Account.into());
                }
                candidate.available(&a)?;
                Result::<Sample>::Ok(Sample::Absent(Observation {
                    at: proof.observed,
                    account: a,
                }))
            };
            let result = self
                .prepare(timeout(Duration::from_secs(20), job), revision)
                .await?;
            let sample = match result {
                Some(Ok(Ok(Sample::Absent(sample)))) => sample,
                Some(Ok(Ok(Sample::Recovered(evidence, missing)))) => {
                    // Commit only independent positive evidence. Missing siblings
                    // keep their entire reservations and require two fresh rounds.
                    if self
                        .run
                        .audit_partial(env.market, &evidence, &missing)
                        .is_err()
                    {
                        return self.inhibit("absence_unconfirmed", true);
                    }
                    self.run.authority.reconnect();
                    self.run.queue_risk(false);
                    self.recovery_probe = None;
                    self.save("order_recovered")?;
                    self.wake = true;
                    return Ok(());
                }
                None => return Ok(()),
                Some(Err(_)) => return self.order_read_failed(clock.bounds_ms()?.1),
                Some(Ok(Err(err)))
                    if matches!(
                        err.downcast_ref::<VenueError>(),
                        Some(VenueError::Transport | VenueError::RateLimit)
                    ) =>
                {
                    return self.order_read_failed(clock.bounds_ms()?.1);
                }
                _ => return self.inhibit("absence_unconfirmed", true),
            };
            if let Some(earlier) = first {
                if self.detach_requested() || self.revision != revision {
                    return Ok(());
                }
                if self.account_changed()
                    || Config::read(env.path)?.binding()? != env.binding
                    || !settle_batch(&mut self.run, &orders, earlier, sample)?
                {
                    return self.inhibit("absence_unconfirmed", true);
                }
                // Persist before a separate ordinary reconciliation can replan.
                self.recovery_probe = None;
                self.save("expired_unobserved")?;
                self.wake = true;
                return Ok(());
            }
            first = Some(sample);
        }
    }
}

#[cfg(test)]
pub(super) fn settle(
    run: &mut Session,
    order: &Order,
    first: Observation,
    second: Observation,
) -> Result<bool> {
    settle_batch(run, std::slice::from_ref(order), first, second)
}

// This is deliberately stricter than available(): all held principal must
// match confirmed local exchange IDs exactly, on both independent reads.
fn holds_explained(ledger: &Ledger, a: &Account) -> bool {
    let mut cash = rust_decimal::Decimal::ZERO;
    let mut hype = rust_decimal::Decimal::ZERO;
    let mut count = 0;
    for o in ledger.active() {
        if o.unacknowledged() {
            continue;
        }
        if o.phase != Phase::Open || !o.oid.is_some_and(|id| a.reported.contains(&id)) {
            return false;
        }
        count += 1;
        match o.side {
            Side::Buy => cash += o.price * o.remaining(),
            Side::Sell => hype += o.remaining(),
        }
    }
    a.reported.len() == count
        && a.manual_buys.is_zero()
        && a.manual_sells.is_zero()
        && a.manual_cost.is_zero()
        && a.total_cash - a.free_cash == cash
        && a.total_hype - a.free_hype == hype
}

fn settle_batch(
    run: &mut Session,
    orders: &[Order],
    first: Observation,
    second: Observation,
) -> Result<bool> {
    let a = &second.account;
    if first.at < run.last_sync
        || second.at.saturating_sub(first.at) < SEPARATION_MS
        || orders.is_empty()
        || !same_expired(run, orders, first.at)
        || first.account != *a
        || a.total_cash != run.expected_cash
        || a.total_hype != run.expected_hype
        || !holds_explained(&run.ledger, a)
    {
        return Ok(false);
    }
    // Close with zero execution, without inventing an OID, exchange rejection,
    // cancellation or trade. Preserve the serial, nonce and closed identity.
    let mut ledger = run.ledger.clone();
    for order in orders {
        ledger.rejected(&order.id)?;
    }
    run.ledger = ledger;
    for order in orders {
        run.clear_placement(&order.id);
        run.backoff.remove(&order.id);
        run.withdrawals.retain(|id| id != &order.id);
    }
    run.reset = true;
    run.queue.clear();
    run.authority.reconnect();
    if run.last_absence_ms > 0 && second.at.saturating_sub(run.last_absence_ms) < 600_000 {
        run.placement_blocked_until = second.at.saturating_add(600_000);
    }
    run.last_absence_ms = second.at;
    run.alarm = Some("expired_unobserved".into());
    Ok(true)
}

fn same_expired(run: &Session, orders: &[Order], at: i64) -> bool {
    let expected = run.expired_placements(at);
    expected.len() == orders.len()
        && orders
            .iter()
            .map(|o| &o.id)
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            == orders.len()
        && orders.iter().all(|o| expected.contains(&o))
}

#[cfg(test)]
mod tests {
    use super::*;
    use grid_engine::{
        WARMUP,
        authority::{Preview, Terms},
        market::mainnet_fixture,
        simulation::{Assumption, Simulation, synthetic},
    };
    use grid_exchange::venue::Fees;
    use rust_decimal::dec;

    #[test]
    fn batch_absence_closes_all_or_none_and_preserves_inventory() {
        let t = synthetic(WARMUP as u64).close_ms();
        let binding = Binding::new(
            Network::Mainnet,
            "0x2222222222222222222222222222222222222222",
            "test",
            b"offline",
            Terms {
                expires_ms: t + 9 * BAR_MS,
                cleanup_ms: 120000,
                allow_restart: true,
            },
        )
        .unwrap();
        let authority = Preview::new(binding.clone(), t)
            .unwrap()
            .approve(&binding, t)
            .unwrap();
        let mut sim = Simulation::demo(Assumption::Normal);
        for i in 0..=WARMUP {
            sim.advance(synthetic(i as u64)).unwrap();
        }
        let mut ledger = sim.paper.ledger;
        for o in ledger.active().cloned().collect::<Vec<_>>() {
            ledger.terminal(&o.id, o.oid.unwrap(), o.filled).unwrap();
        }
        let snap = Snapshot {
            account: ledger.simulated_account(),
            open: vec![],
            fees: Fees {
                maker: dec!(0.0004),
                taker: dec!(0.0007),
                referral_discount: dec!(0),
            },
        };
        let mut run = Session::new(authority, ledger, t);
        run.history = sim.model.history().iter().cloned().collect();
        run.checkpoint = String::from_utf8(sim.model.checkpoint().unwrap()).unwrap();
        run.confirm(&snap, t).unwrap();
        let mid = sim.model.signal().unwrap().close;
        let book = Book {
            bid: mid - dec!(0.001),
            ask: mid + dec!(0.001),
            at: t,
        };
        let (ids, action) = run
            .place_batch(&mainnet_fixture(), &sim.model, &snap, book, 2)
            .unwrap()
            .unwrap();
        assert_eq!(ids.len(), 2);
        let pending = run.reserve_batch(ids, action, t, t + 5000).unwrap();
        run.outcomes(&pending, &[Outcome::Unknown; 2]).unwrap();
        let orders = run
            .expired_placements(t + 40000)
            .into_iter()
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(orders.len(), 2);
        let sample = |at| Observation {
            at: t + at,
            account: snap.account.clone(),
        };
        let before = serde_json::to_vec(&run).unwrap();
        assert!(!settle_batch(&mut run, &orders[..1], sample(40000), sample(45000)).unwrap());
        assert!(!settle_batch(&mut run, &orders, sample(40000), sample(44999)).unwrap());
        assert_eq!(serde_json::to_vec(&run).unwrap(), before);
        let cash = run.ledger.cash();
        let lots = run.ledger.lots().to_vec();
        assert!(settle_batch(&mut run, &orders, sample(40000), sample(45000)).unwrap());
        assert!(run.placement_expiry.is_none() && run.backoff.is_empty());
        assert_eq!(run.ledger.cash(), cash);
        assert_eq!(run.ledger.lots(), lots);
        assert!(
            orders
                .iter()
                .all(|o| run.ledger.order(&o.id).unwrap().phase == Phase::Closed)
        );
        assert!(!settle_batch(&mut run, &orders, sample(40000), sample(45000)).unwrap());
    }
}
