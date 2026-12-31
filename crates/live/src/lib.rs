//! Single writer. Network waits are interruptible by risk, control and close events.
mod audit;
mod config;
mod recovery;
mod runner;
#[cfg(test)]
mod tests;
use config::{Config, Ownership};
use grid_api::monitor::Monitor;
use grid_engine::{
    BAR_MS,
    authority::{Access, Binding, Block, Checks, Intent},
    execution::{Action, BatchPending as Pending, BatchSession as Session},
    ledger::{Account, Ledger, Phase, Risk},
    market::{Market, Network, Side},
    planner::Book,
    signal::Model,
};
use grid_exchange::{
    changes,
    feed::{self, Tick},
    venue::{AccountClient, Clock, OrderId, OrderState, Outcome, Snapshot, Venue, book_time_valid},
};
use grid_signer::Signer;
use grid_store::Store;
pub use runner::launch;
use serde_json::json;
use std::{
    future::Future,
    io::{self, BufRead, IsTerminal},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tokio::{
    sync::{mpsc, oneshot},
    time::{sleep, timeout},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

fn wall() -> i64 {
    grid_engine::unix_ms().unwrap_or(0)
}

async fn wait_for_detach(detach: &mut Option<oneshot::Receiver<()>>) {
    match detach {
        Some(rx) => {
            let _ = rx.await;
        }
        None => std::future::pending().await,
    }
}

enum Work {
    Wait,
    Prepare(u64),
    InFlight,
}

struct Driver {
    run: Session,
    model: Model,
    db: Store,
    seq: u64,
    ticks: mpsc::Receiver<Tick>,
    commands: mpsc::Receiver<String>,
    changes: Option<mpsc::Receiver<()>>,
    detach: Option<oneshot::Receiver<()>>,
    detaching: bool,
    monitor: Option<Monitor>,
    archive: grid_view::live::Archive,
    book: Option<Book>,
    synced: bool,
    revision: u64,
    verified: Option<Account>,
    external: Option<(rust_decimal::Decimal, rust_decimal::Decimal)>,
    stopping: Option<Instant>,
    wake: bool,
    recovery_probe: Option<Instant>,
    next_work: Option<Duration>,
}
impl Driver {
    fn begin_detach(&mut self) {
        self.detach = None;
        self.detaching = true;
        self.wake = true;
    }

    // Also check between awaits, especially after committing the dispatch intent.
    fn detach_requested(&mut self) -> bool {
        if self
            .detach
            .as_mut()
            .is_some_and(|rx| !matches!(rx.try_recv(), Err(oneshot::error::TryRecvError::Empty)))
        {
            self.begin_detach();
        }
        self.detaching
    }

    fn status(&self, now: i64) -> serde_json::Value {
        let l = &self.run.ledger;
        let a = self.verified.as_ref().and_then(|a| l.available(a).ok());
        json!({"intent":self.run.authority.intent(),"time":now,"close":l.last_close(),"bookAgeMs":self.book.map(|b|now.saturating_sub(b.at)),"auditMs":self.run.last_sync,"alarm":self.run.alarm,"halted":l.halted(),"openOrPending":l.active().count(),"pending":l.active().filter(|o|o.pending()).count(),"cancelQueue":self.run.withdrawals.len(),"cash":l.cash(),"hype":l.hype(),"availableCash":a.map(|v|v.cash),"availableHype":a.map(|v|v.hype),"reserveGap":a.map(|v|v.gap)})
    }
    fn save(&mut self, kind: &str) -> Result<()> {
        let now = wall();
        let status = self.status(now);
        let mut archive = self.archive;
        self.seq = self.db.commit(
            self.seq,
            now,
            kind,
            &serde_json::to_vec(&self.run)?,
            &archive.encode(
                status.clone(),
                self.seq + 1,
                &self.run,
                &self.model,
                self.verified.as_ref(),
                now,
            )?,
        )?;
        self.archive = archive;
        if let Some(view) = &self.monitor {
            view.committed(self.seq);
        }
        if kind != "audit" {
            eprintln!("{kind} {status}");
        }
        Ok(())
    }
    fn inhibit(&mut self, reason: &str, withdraw: bool) -> Result<()> {
        self.verified = None;
        self.run.authority.reconnect();
        if withdraw {
            self.run.queue_risk(true);
        }
        self.revision += 1;
        if self.run.alarm.as_deref() != Some(reason) {
            self.run.alarm = Some(reason.into());
            self.save("alarm")?;
        }
        Ok(())
    }
    fn control(&mut self, cmd: &str) -> Result<()> {
        self.external = None;
        match cmd {
            c if c.starts_with("accept-external ")
                && self.run.authority.intent() == Intent::Paused
                && self.run.ledger.active().next().is_none() =>
            {
                let parse = |v: &str| rust_decimal::Decimal::from_str_exact(v).ok();
                let mut parts = c.split_ascii_whitespace().skip(1);
                let totals = parts
                    .next()
                    .and_then(parse)
                    .zip(parts.next().and_then(parse));
                if totals.is_none() || parts.next().is_some() {
                    eprintln!("Expected exact USDC and HYPE totals");
                    return Ok(());
                }
                self.external = totals;
            }
            "pause" => self.run.authority.pause(),
            "resume" if self.stopping.is_none() => self.run.authority.resume(),
            "stop" => {
                self.run.authority.stop();
                self.stopping.get_or_insert(Instant::now());
            }
            "revoke" => {
                self.run.authority.revoke();
                self.run.alarm = Some("revoked_check_resting_orders".into());
            }
            "status" => {
                println!("{}", self.status(wall()));
                return Ok(());
            }
            _ => {
                eprintln!("Commands: status | pause | resume | stop | revoke");
                return Ok(());
            }
        }
        self.revision += 1;
        self.verified = None;
        self.wake = true;
        if cmd != "resume" {
            self.run.queue_risk(true);
        }
        self.save("control")
    }
    fn tick(&mut self, tick: Tick) -> Result<()> {
        match tick {
            Tick::Offline => {
                let online = self.synced;
                self.synced = false;
                self.book = None;
                self.wake |= online;
                self.inhibit("feed_offline", online)?;
            }
            Tick::Sync(bars, now) => {
                self.book = None;
                let mut model = self.model.clone();
                // A malformed replay cannot partially move the cash ledger or protection state.
                let old = serde_json::to_vec(&self.run)?;
                if self.run.sync(&mut model, &bars, now).is_err() {
                    self.run = serde_json::from_slice(&old)?;
                    self.synced = false;
                    return self.inhibit("history_conflict_or_gap", true);
                }
                self.model = model;
                self.synced = true;
                self.revision += 1;
                self.verified = None;
                self.run.authority.reconnect();
                self.run.queue_risk(false);
                self.wake = true;
                self.save("close")?;
            }
            Tick::Book(b) if self.synced => {
                let book = Book {
                    bid: b.bid,
                    ask: b.ask,
                    at: b.time,
                };
                let before = self.run.circuit.active;
                let reconciled = self.verified.is_some()
                    && (0..=10_000).contains(&(b.time - self.run.last_sync));
                if self.run.mark(&self.model, book, reconciled).is_err() {
                    self.book = None;
                    return self.inhibit("book_time", true);
                }
                self.book = Some(book);
                if before != self.run.circuit.active {
                    self.revision += 1;
                    self.wake = true;
                    self.run.queue_risk(false);
                    self.save("risk")?;
                }
            }
            _ => (),
        }
        Ok(())
    }
    // Signed bytes live only inside this call chain. Poll risk and controls first,
    // including while a REST read, bridge process or exchange write is pending.
    async fn during<T>(&mut self, job: impl Future<Output = T>) -> Result<T> {
        self.drive(job, Work::InFlight)
            .await?
            .ok_or_else(|| "interrupted write".into())
    }
    // Clock and order-status reads remain useful across revisions, but can be
    // dropped immediately on EOF, just like an idle timer.
    async fn wait<T>(&mut self, job: impl Future<Output = T>) -> Result<Option<T>> {
        self.drive(job, Work::Wait).await
    }
    /// Abort only work that cannot have sent a transaction. A polled write
    /// always goes through `during`, even after a stop or circuit trip.
    async fn prepare<T>(
        &mut self,
        job: impl Future<Output = T>,
        revision: u64,
    ) -> Result<Option<T>> {
        self.drive(job, Work::Prepare(revision)).await
    }
    async fn drive<T>(&mut self, job: impl Future<Output = T>, work: Work) -> Result<Option<T>> {
        tokio::pin!(job);
        loop {
            if self.detaching {
                // Once submitted, finish the write and let dispatch persist its receipt.
                return Ok(match work {
                    Work::InFlight => Some(job.await),
                    Work::Prepare(_) | Work::Wait => None,
                });
            }
            if matches!(work, Work::Prepare(revision) if self.revision != revision) {
                return Ok(None);
            }
            tokio::select! {biased;
                _=wait_for_detach(&mut self.detach)=>self.begin_detach(),
                signal=tokio::signal::ctrl_c()=>{
                    signal?;
                    // Ctrl+C may be broadcast to the entire workbench process
                    // group. A pipe-owned child must detach like stdin EOF.
                    if self.detach.is_some() { self.begin_detach(); } else { self.control("stop")?; }
                },
                Some(cmd)=self.commands.recv()=>self.control(&cmd)?,
                tick=self.ticks.recv()=>self.tick(tick.ok_or("market task stopped; check resting orders")?)?,
                answer=&mut job=>{
                    // EOF can arrive in the same poll that completes the job.
                    if self.detach_requested() && !matches!(work, Work::InFlight) {
                        return Ok(None);
                    }
                    return Ok(Some(answer));
                },
            }
        }
    }
    fn account_changed(&self) -> bool {
        self.changes.as_ref().is_some_and(|rx| !rx.is_empty())
    }
    fn fresh(&self, now: i64) -> bool {
        self.synced
            && self
                .book
                .is_some_and(|b| book_time_valid(b.at, now) && b.at / BAR_MS == now / BAR_MS)
    }
    fn final_check(
        &mut self,
        binding: &Binding,
        p: &Pending,
        now: i64,
        revision: u64,
        account: Option<&Account>,
    ) -> bool {
        if now >= p.deadline || self.revision != revision {
            return false;
        }
        let l = &self.run.ledger;
        if p.ids.is_empty() {
            return false;
        }
        let access = self.run.authority.check(
            binding,
            now,
            Checks {
                exclusive: true,
                market_fresh: self.fresh(now)
                    && l.last_close() == now / BAR_MS * BAR_MS
                    && (0..=10_000).contains(&(now - self.run.last_sync)),
                outcomes_known: !l
                    .active()
                    .any(|other| !p.ids.contains(&other.id) && other.pending()),
            },
        );
        match p.action {
            Action::Cancel(_) => {
                !matches!(access, Access::ReadOnly(_))
                    && p.ids
                        .iter()
                        .all(|id| l.order(id).is_some_and(|o| o.phase == Phase::Cancelling))
            }
            Action::Place(_) => {
                if self.account_changed()
                    || access != Access::Trading
                    || l.halted()
                    || l.direction() != 0
                    || self.run.reset
                    || !self.run.withdrawals.is_empty()
                {
                    return false;
                }
                let Some(a) = account.and_then(|a| l.available(a).ok()) else {
                    return false;
                };
                let Some(mid) = self.book.and_then(|b| b.mid().ok()) else {
                    return false;
                };
                p.ids.iter().all(|id| {
                    l.order(id).is_some_and(|o| {
                        o.phase == Phase::Unknown
                            && if o.side == Side::Buy {
                                l.buy_funded(o, &a) && o.price < mid
                            } else {
                                o.price > mid
                            }
                    })
                })
            }
        }
    }
}

struct Environment<'a> {
    client: AccountClient<'a>,
    venue: &'a Venue,
    market: &'a Market,
    cfg: &'a Config,
    path: &'a Path,
    binding: Binding,
    signer: Signer,
}
impl Driver {
    async fn dispatch(
        &mut self,
        env: &Environment<'_>,
        clock: &Clock,
        p: Pending,
        before: Ledger,
        queue: std::collections::VecDeque<grid_engine::ledger::Target>,
    ) -> Result<()> {
        let revision = self.revision;
        self.verified = None;
        let batch_start = Instant::now();
        self.run.preparing = Some(p.ids.clone());
        self.save("preparing")?;
        let signer_reserved = env.venue.reserve_signer().is_ok();
        if !signer_reserved {
            let work = match p.action {
                Action::Cancel(_) => grid_exchange::venue::RequestWork::Cancel {
                    status_reads: p.ids.len(),
                },
                Action::Place(_) => grid_exchange::venue::RequestWork::Place,
            };
            self.defer_budget(work);
        }
        let mut blocked = if signer_reserved {
            "not_sent_signer"
        } else {
            "not_sent_signer_budget"
        };
        let sign_start = Instant::now();
        let signer_result = if signer_reserved {
            self.prepare(env.signer.sign_batch(&env.binding, &p), revision)
                .await?
                .and_then(|r| r.ok())
        } else {
            None
        };
        let sign_ms = sign_start.elapsed().as_millis();
        let mut valid = None;
        if let Some(bytes) = signer_result {
            let checked = match p.action {
                Action::Place(_) => {
                    let remaining = p
                        .deadline
                        .saturating_sub(clock.bounds_ms().map_or(p.deadline, |v| v.1))
                        .max(0) as u64;
                    self.prepare(
                        timeout(
                            Duration::from_millis(remaining),
                            env.client.snapshot(&before),
                        ),
                        revision,
                    )
                    .await?
                    .and_then(|r| r.ok()?.ok())
                }
                Action::Cancel(_) => None,
            };
            let same = match p.action {
                Action::Cancel(_) => true,
                Action::Place(_) => checked.as_ref().is_some_and(|s| {
                    s.fees.maker.abs() <= before.limits().fee
                        && ((s.account.manual_buys.is_zero() && s.account.manual_sells.is_zero())
                            || s.fees.taker.abs() <= before.limits().fee)
                        && s.account.total_cash == self.run.expected_cash
                        && s.account.total_hype == self.run.expected_hype
                        && p.ids.iter().all(|id| {
                            self.run
                                .ledger
                                .order(id)
                                .is_some_and(|o| !s.open.iter().any(|r| r.price == o.price))
                        })
                }),
            };
            blocked = if same {
                "not_sent_final_check"
            } else if checked.is_none() {
                "not_sent_account_read"
            } else {
                "not_sent_account_check"
            };
            if same
                && let Ok((_, now)) = clock.bounds_ms()
                && let Ok(cfg) = Config::read(env.path)
                && cfg.binding()? == env.binding
                && self.final_check(
                    &env.binding,
                    &p,
                    now,
                    revision,
                    checked.as_ref().map(|s| &s.account),
                )
            {
                valid = Some(bytes);
            }
        }
        self.run.preparing = None;
        let Some(bytes) = valid else {
            self.run.unsent_batch(&p, &before, queue)?;
            if !self.detaching {
                if self.revision != revision
                    || (matches!(p.action, Action::Place(_)) && self.account_changed())
                {
                    blocked = "not_sent_interrupted";
                }
                self.inhibit(blocked, false)?;
            }
            return self.save("not_sent");
        };
        // Only this transition creates an uncertain transport outcome on restart.
        self.save("intent")?;
        let still_valid = self.commands.is_empty()
            && (matches!(p.action, Action::Cancel(_)) || !self.account_changed())
            && self.ticks.is_empty()
            && !self.ticks.is_closed()
            && clock.bounds_ms().is_ok_and(|(_, high)| {
                high < p.deadline
                    && (matches!(p.action, Action::Cancel(_))
                        || (self.fresh(high) && high - self.run.last_sync <= 10_000))
            });
        if self.detach_requested() || !still_valid {
            self.run.unsent_batch(&p, &before, queue)?;
            return self.save("not_sent");
        }
        // No intervening await between the final gate and first transport poll.
        let submit_start = Instant::now();
        let transport = env.client.submit_batch(bytes, p.ids.len());
        tokio::pin!(transport);
        let result = match futures_util::poll!(&mut transport) {
            std::task::Poll::Ready(r) => r,
            std::task::Poll::Pending => self.during(transport).await?,
        };
        let submit_ms = submit_start.elapsed().as_millis();
        if result.len() == p.ids.len() && result.iter().all(|o| *o == Outcome::NotSent) {
            self.run.unsent_batch(&p, &before, queue)?;
            self.inhibit("transport_preflight_rejected", false)?;
            return self.save("not_sent");
        }
        let rejected = result.as_slice() == [Outcome::Rejected];
        self.run.outcomes(&p, &result)?;
        if rejected && !self.run.reset && self.run.ledger.last_close() == before.last_close() {
            self.run.restore_rejected(&before, queue);
        }
        self.run.authority.reconnect();
        // A receipt needs one fresh audit. Do not spend a normal idle interval
        // between cancellation, reconciliation and the new quote batch.
        if self.run.backoff.is_empty()
            && !result
                .iter()
                .any(|o| matches!(o, Outcome::RejectedPause | Outcome::Rejected))
        {
            self.next_work = Some(Duration::from_millis(500));
        }
        self.save("receipt")?;
        let action = match p.action {
            Action::Place(_) => "place",
            Action::Cancel(_) => "cancel",
        };
        let unknown = result.iter().filter(|o| **o == Outcome::Unknown).count();
        let rejected = result
            .iter()
            .filter(|o| matches!(o, Outcome::Rejected | Outcome::RejectedPause))
            .count();
        eprintln!(
            "grid_perf at={} event={action} ms={} count={} sign_ms={sign_ms} submit_ms={submit_ms} unknown={unknown} rejected={rejected}",
            wall(),
            batch_start.elapsed().as_millis(),
            p.ids.len()
        );
        Ok(())
    }
}
