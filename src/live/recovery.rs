//! An explicit missing lookup is a reason to gather more evidence. A timeout,
//! an empty order book or matching balances alone cannot release inventory.
use super::*;
use hype_grid::{ledger::Order, venue::VenueError};

const SEPARATION_MS: i64 = 5_000;

pub(super) struct Observation {
    pub(super) at: i64,
    pub(super) account: Account,
}

impl Driver {
    pub(super) async fn verify_absence(
        &mut self,
        env: &Environment<'_>,
        clock: &Clock,
        revision: u64,
    ) -> Result<()> {
        let Some(order) = self.run.expired_placement(clock.bounds_ms()?.0).cloned() else {
            return self.inhibit("order_evidence_missing", true);
        };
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
            let mut candidate = self.run.ledger.clone();
            // Only this disposable projection omits the reservation. Audit all
            // other orders and replay the normal inclusive, anchored fill window.
            candidate.rejected(&order.id)?;
            let started = self.run.started;
            let deadlines = self.run.cancel_deadlines.clone();
            let job = async {
                let ((), proof) = tokio::try_join!(
                    async {
                        env.client.check_absence(&candidate, &order).await?;
                        Result::<()>::Ok(())
                    },
                    audit::collect(
                        &env.client,
                        env.market,
                        clock,
                        candidate.clone(),
                        started,
                        deadlines
                    )
                )?;
                let a = proof.snapshot.account;
                if !proof.snapshot.open.is_empty()
                    || a.free_cash != a.total_cash
                    || a.free_hype != a.total_hype
                    || !a.reported.is_empty()
                    || proof.snapshot.fees.maker.abs() > candidate.limits().fee
                    || clock.bounds_ms()?.1 - proof.observed > 10_000
                {
                    return Err(VenueError::Account.into());
                }
                candidate.available(&a)?;
                Result::<Observation>::Ok(Observation {
                    at: proof.observed,
                    account: a,
                })
            };
            let result = self
                .prepare(timeout(Duration::from_secs(10), job), revision)
                .await?;
            let sample = match result {
                Some(Ok(Ok(sample))) => sample,
                None => return Ok(()),
                _ => return self.inhibit("absence_unconfirmed", true),
            };
            if let Some(earlier) = first {
                if self.detach_requested() || self.revision != revision {
                    return Ok(());
                }
                if self.account_changed()
                    || Config::read(env.path)?.binding()? != env.binding
                    || !settle(&mut self.run, &order, earlier, sample)?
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

pub(super) fn settle(
    run: &mut Session,
    order: &Order,
    first: Observation,
    second: Observation,
) -> Result<bool> {
    let a = &second.account;
    if first.at < run.last_sync
        || second.at.saturating_sub(first.at) < SEPARATION_MS
        || run.expired_placement(first.at) != Some(order)
        || first.account != *a
        || a.total_cash != run.expected_cash
        || a.total_hype != run.expected_hype
        || a.free_cash != a.total_cash
        || a.free_hype != a.total_hype
        || !a.reported.is_empty()
    {
        return Ok(false);
    }
    // Close with zero execution, without inventing an OID, exchange rejection,
    // cancellation or trade. Preserve the serial, nonce and closed identity.
    run.ledger.rejected(&order.id)?;
    run.placement_expiry = None;
    run.backoff.remove(&order.id);
    run.withdrawals.retain(|id| id != &order.id);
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
