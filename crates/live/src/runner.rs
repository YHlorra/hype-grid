use super::*;
use futures_util::{StreamExt, stream};
use grid_engine::market::MAX_BATCH_ORDERS;
use grid_exchange::venue::RequestWork;

const RECOVERY_INTERVAL: Duration = Duration::from_secs(60);
const VISIBILITY_MS: i64 = 45_000;
const NORMAL_DELAY: Duration = Duration::from_secs(8);
const EVENT_INTERVAL: Duration = Duration::from_secs(2);

impl Driver {
    // A brief read outage never authorizes a trade or releases a reservation.
    // Keep confirmed orders in place during a bounded retry. Unknown outcomes,
    // balance conflicts and expiry/stop/withdrawal work still take priority.
    pub(super) fn defer_range_read(&self, now: i64) -> bool {
        let r = &self.run;
        r.ledger.range().is_some()
            && r.authority.intent() == Intent::Running
            && r.last_sync > 0
            && (0..60_000).contains(&(now - r.last_sync))
            && r.withdrawals.is_empty()
            && r.backoff.is_empty()
            && !r.ledger.active().any(|o| o.pending())
            && self.fresh(now)
    }
    // A resting acknowledgement can become visible before all read APIs agree.
    // Do not infer a fill, release funds, replace or sign on an inconsistent read.
    pub(super) fn order_read_failed(&mut self, now: i64) -> Result<()> {
        let retry = self.defer_range_read(now)
            && self.run.ledger.active().any(|o| {
                matches!(
                    o.quote_purpose(),
                    grid_engine::ledger::QuotePurpose::Range { .. }
                        | grid_engine::ledger::QuotePurpose::Carry { .. }
                ) && o.phase == Phase::Open
                    && o.oid.is_some()
                    && (0..VISIBILITY_MS).contains(&(now - o.created))
            });
        // An unknown submission can miss its first post-expiry lookup. Allow
        // one more recovery interval for that case, without unfreezing anything.
        let grace = VISIBILITY_MS + RECOVERY_INTERVAL.as_millis() as i64;
        let recovering = self.run.ledger.range().is_some()
            && self.fresh(now)
            && self.run.authority.intent() == Intent::Running
            && self.run.withdrawals.is_empty()
            && self.run.ledger.active().any(|o| o.unacknowledged())
            && self
                .run
                .ledger
                .active()
                .filter(|o| o.pending())
                .all(|o| o.unacknowledged() && (0..grace).contains(&(now - o.created)));
        self.inhibit("order_evidence_missing", !(retry || recovering))
    }
    pub(super) fn refresh_policy(&mut self, path: &Path, access: Access) -> Result<()> {
        if access != Access::Trading || !self.run.ledger.carry_active() {
            return Ok(());
        }
        let policy = match Config::policy(path) {
            Ok(None) => return Ok(()),
            Ok(Some(p)) if Some(p) == self.run.ledger.carry_policy() => return Ok(()),
            Ok(Some(p)) => p,
            Err(_) => {
                eprintln!("Invalid local policy. Keeping committed Carry settings.");
                return Ok(());
            }
        };
        if self.run.switch_policy(policy, access)? {
            self.revision += 1;
            self.save("carry_policy")?;
        }
        Ok(())
    }

    fn budget_wait(&self, work: RequestWork) -> Duration {
        let l = &self.run.ledger;
        Venue::request_wait(
            l.active().count(),
            l.fills_from(i64::MIN).next_back().is_some() || l.active().any(|o| !o.filled.is_zero()),
            work,
        )
    }
    pub(super) fn defer_budget(&mut self, work: RequestWork) -> bool {
        let wait = self.budget_wait(work);
        if wait.is_zero() {
            return false;
        }
        eprintln!(
            "grid_perf at={} event=budget work={work:?} wait_ms={}",
            wall(),
            wait.as_millis()
        );
        // Bound the sleep so clock, feed, cleanup and funding changes are rechecked.
        self.next_work = Some(wait.clamp(Duration::from_millis(50), Duration::from_secs(10)));
        true
    }
    async fn cycle(&mut self, env: &Environment<'_>, clock: &Clock) -> Result<()> {
        let b = &env.binding;
        let terms = b.terms();
        let now = clock.bounds_ms()?.1;
        if Config::read(env.path)?.binding()? != *b {
            return Err("configuration changed, no further signing; check resting orders".into());
        }
        let permission = self.run.access(b, now, self.fresh(now));
        if matches!(
            permission,
            Access::ReadOnly(
                Block::BindingChanged
                    | Block::RestartDenied
                    | Block::ClockRollback
                    | Block::MissingLock
            )
        ) {
            return Err("execution authority lost; check resting orders".into());
        }
        if matches!(
            permission,
            Access::CancelOnly(Block::Cleanup | Block::Paused | Block::Stopped)
        ) {
            self.run.queue_risk(true);
        }
        self.prepare_interpreter(env, clock, !matches!(permission, Access::ReadOnly(_)));
        // Risk-reducing operations can still be proven independently on an
        // unhealthy account. Do not overwrite a previous uncertain action.
        let candidates: Vec<_> = self
            .run
            .withdrawals
            .iter()
            .filter(|id| {
                self.run
                    .ledger
                    .order(id)
                    .is_some_and(|o| o.phase == Phase::Open)
            })
            .take(MAX_BATCH_ORDERS)
            .cloned()
            .collect();
        if !candidates.is_empty() && !matches!(permission, Access::ReadOnly(_)) {
            if self.defer_budget(RequestWork::Cancel {
                status_reads: candidates.len(),
            }) {
                return self.inhibit("not_sent_signer_budget", false);
            }
            let job = stream::iter(candidates.iter())
                .map(|id| env.client.order_status(OrderId::Cloid(id)))
                .buffered(4)
                .collect::<Vec<_>>();
            let Some(results) = self.wait(job).await? else {
                return Ok(());
            };
            let mut rows = Vec::new();
            for (id, status) in candidates.into_iter().zip(results) {
                if let Ok(s) = status
                    && s.state == OrderState::Open
                    && s.order.cloid.as_ref() == Some(&id)
                    && self.run.withdrawals.contains(&id)
                    && self
                        .run
                        .ledger
                        .order(&id)
                        .is_some_and(|o| o.phase == Phase::Open)
                {
                    rows.push(s.order)
                }
            }
            let now = clock.bounds_ms()?.1;
            if !rows.is_empty()
                && !matches!(
                    self.run.access(b, now, self.fresh(now)),
                    Access::ReadOnly(_)
                )
                && now < terms.expires_ms - 1
            {
                let before = self.run.ledger.clone();
                let (ids, action) = self.run.cancel_batch(env.market, &env.cfg.account, &rows)?;
                let p = self
                    .run
                    .reserve_batch(ids, action, now, terms.expires_ms - 1)?;
                return self
                    .dispatch(env, clock, p, before, self.run.queue.clone())
                    .await;
            }
        }
        // A restored expired placement gets an immediate read-only audit once
        // market sync has finished. Never retry the original exchange write.
        let expired = self.run.expired_placement(clock.bounds_ms()?.0).is_some();
        let recovery_due = expired
            && self.synced
            && self
                .recovery_probe
                .is_none_or(|t| t.elapsed() >= RECOVERY_INTERVAL);
        if !self.run.probe(now)? && !recovery_due {
            return Ok(());
        }
        if expired && self.synced {
            self.recovery_probe = Some(Instant::now());
        }
        if !self.run.backoff.is_empty() {
            self.save("probe")?;
        }
        let revision = self.revision;
        if self.defer_range_read(now) {
            let work = if !self.run.queue.is_empty() && !self.run.reset {
                RequestWork::Place
            } else {
                RequestWork::Audit
            };
            if self.defer_budget(work) {
                return self.inhibit("read_budget", false);
            }
        }
        let audit_start = Instant::now();
        let job = audit::collect(
            &env.client,
            env.market,
            clock,
            self.run.ledger.clone(),
            self.run.started,
            self.run.cancel_deadlines.clone(),
            self.run.reset || !self.run.queue.is_empty() || self.run.ledger.range().is_none(),
        );
        let Some(proof) = self
            .prepare(timeout(Duration::from_secs(10), job), revision)
            .await?
        else {
            return Ok(());
        };
        let proof = match proof {
            Ok(Ok(proof)) => proof,
            Ok(Err(err))
                if err.downcast_ref::<grid_exchange::venue::VenueError>()
                    == Some(&grid_exchange::venue::VenueError::MissingOrder) =>
            {
                if expired && self.synced && self.revision == revision {
                    return self.verify_absence(env, clock, revision).await;
                }
                return self.order_read_failed(clock.bounds_ms()?.1);
            }
            Ok(Err(err))
                if err.downcast_ref::<grid_exchange::venue::VenueError>()
                    == Some(&grid_exchange::venue::VenueError::UnknownOrder) =>
            {
                return self.order_read_failed(clock.bounds_ms()?.1);
            }
            Ok(Err(err)) => {
                use grid_exchange::venue::VenueError;
                let why = err.downcast_ref::<VenueError>().copied();
                let transient = matches!(why, Some(VenueError::RateLimit | VenueError::Transport));
                if self.run.ledger.range().is_some() {
                    eprintln!("V3 account read failed: {why:?}");
                }
                if transient && self.defer_range_read(clock.bounds_ms()?.1) {
                    return self.inhibit("read_retry", false);
                }
                return self.inhibit("account_evidence_missing", true);
            }
            Err(_) => {
                let retry = self.defer_range_read(clock.bounds_ms()?.1);
                return self.inhibit(
                    if retry {
                        "read_retry"
                    } else {
                        "account_evidence_missing"
                    },
                    !retry,
                );
            }
        };
        if revision != self.revision {
            return Ok(());
        }
        let snap = proof.snapshot;
        if self.run.apply_audit(proof.checked).is_err() {
            return self.inhibit("fill_conflict", true);
        }
        if let Some(totals) = self.external.take() {
            self.run.accept_external(&snap, totals)?;
            self.save("external_review")?;
        }
        if self.run.confirm(&snap, proof.observed).is_err() {
            self.inhibit("account_not_balanced", true)?;
            return self.save("unverified");
        }
        self.verified = Some(snap.account.clone());
        eprintln!(
            "grid_perf at={} event=audit ms={} orders={}",
            wall(),
            audit_start.elapsed().as_millis(),
            self.run.ledger.active().count()
        );
        if recovery_due {
            self.wake = true;
            return self.save("order_recovered");
        }
        let now = clock.bounds_ms()?.1;
        let access = self.run.access(b, now, self.fresh(now));
        self.run.queue_risk(matches!(access, Access::CancelOnly(_)));
        if let Access::ReadOnly(reason) = access {
            self.run.alarm = Some(format!("read_only_{reason:?}"));
            return self.save("read_only");
        }
        if access == Access::Trading
            && let Some(book) = self.book
        {
            self.refresh_policy(env.path, access)?;
            self.run.retarget(env.market, &self.model, &snap, book)?;
        }
        let before = self.run.ledger.clone();
        let queue = self.run.queue.clone();
        let mut until = terms.expires_ms - 1;
        let to_cancel = self
            .run
            .cancellations(access)
            .take(MAX_BATCH_ORDERS)
            .map(|o| {
                snap.open
                    .iter()
                    .find(|r| Some(r.oid) == o.oid && r.cloid.as_ref() == Some(&o.id))
                    .cloned()
                    .ok_or(Risk::Ownership)
            })
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let prepared = if !to_cancel.is_empty() {
            if self.defer_budget(RequestWork::Cancel { status_reads: 0 }) {
                return self.inhibit("not_sent_signer_budget", false);
            }
            Some(
                self.run
                    .cancel_batch(env.market, &env.cfg.account, &to_cancel)?,
            )
        } else if access == Access::Trading
            && self.run.withdrawals.is_empty()
            && now + 1 < until - terms.cleanup_ms
        {
            if now < self.run.placement_blocked_until {
                self.run.alarm = Some("placement_cooldown".into());
                return self.save("audit");
            }
            if self.account_changed() {
                self.verified = None;
                self.run.authority.reconnect();
                return self.save("account_changed");
            }
            if self.run.queue.is_empty() && self.run.ledger.range().is_some() {
                return self.save("audit");
            }
            let Some(capacity) = proof.capacity else {
                // A policy change during a read-only audit created new work.
                // Never turn a skipped allowance lookup into a spending permit.
                self.wake = true;
                return self.save("audit");
            };
            let Ok(capacity) = capacity else {
                self.run.alarm = Some("address_limit_unavailable".into());
                return self.save("audit");
            };
            if capacity == 0 {
                self.run.alarm = Some("address_limit".into());
                return self.save("audit");
            }
            if self.defer_budget(RequestWork::Submit) {
                // Keep the verified snapshot and queue. No speculative order,
                // durable nonce or signed bytes when the next recheck cannot fit.
                return self.save("audit");
            }
            until = (until - terms.cleanup_ms).min((now / BAR_MS + 1) * BAR_MS - 1);
            if until - now < 1000 {
                None
            } else {
                self.run.place_batch(
                    env.market,
                    &self.model,
                    &snap,
                    self.book.ok_or(Risk::Stale)?,
                    capacity,
                )?
            }
        } else {
            self.run.alarm.get_or_insert_with(|| format!("{access:?}"));
            None
        };
        if let Some((ids, action)) = prepared {
            let p = self.run.reserve_batch(ids, action, now, until)?;
            self.dispatch(env, clock, p, before, queue).await?;
        } else {
            self.save("audit")?;
        }
        Ok(())
    }
    // A failed refresh is distinct from an invalid exchange timestamp.
    // No signing on this cycle, even if the previous bounds are still valid.
    pub(super) fn clock_failed(
        &mut self,
        error: grid_exchange::venue::VenueError,
        previous_high: Option<i64>,
    ) -> Result<()> {
        use grid_exchange::venue::VenueError;
        let terms = self.run.authority.binding().terms();
        let retry = matches!(error, VenueError::Transport | VenueError::RateLimit)
            && previous_high.is_some_and(|now| {
                now < terms.expires_ms - terms.cleanup_ms
                    && self.run.ledger.last_close() == now / BAR_MS * BAR_MS
                    && self.defer_range_read(now)
            });
        if retry {
            self.inhibit("clock_retry", false)
        } else {
            self.inhibit("clock_unavailable", true)
        }
    }

    async fn next_cycle(
        &mut self,
        env: &Environment<'_>,
        clock: &mut Clock,
        sampled: &mut Instant,
    ) -> Result<Duration> {
        if sampled.elapsed() > Duration::from_secs(28) || clock.bounds_ms().is_err() {
            let Some(sample) = self.wait(env.venue.clock()).await? else {
                return Ok(Duration::ZERO);
            };
            match sample {
                Ok(c) => {
                    *clock = c;
                    *sampled = Instant::now();
                }
                Err(error) => {
                    self.clock_failed(error, clock.bounds_ms().ok().map(|(_, high)| high))?;
                    return Ok(Duration::from_secs(10));
                }
            }
        }
        if self.detach_requested() {
            return Ok(Duration::ZERO);
        }
        self.next_work = None;
        if let Err(e) = self.cycle(env, clock).await {
            if e.downcast_ref::<grid_exchange::venue::VenueError>()
                .is_some()
            {
                self.inhibit("venue_unavailable", true)?;
            } else {
                return Err(e);
            }
        }
        let delay = if let Some(wait) = self.next_work.take() {
            wait
        } else if !self.run.backoff.is_empty()
            || (!self.run.withdrawals.is_empty() && self.run.alarm.is_none())
        {
            Duration::from_secs(1)
        } else if matches!(
            self.run.alarm.as_deref(),
            Some("not_sent_signer" | "not_sent_account_read" | "not_sent_signer_budget")
        ) {
            Duration::from_secs(20)
        } else if self.run.alarm.is_some() {
            Duration::from_secs(12)
        } else {
            NORMAL_DELAY
        };
        self.prepare_interpreter(env, clock, delay >= NORMAL_DELAY);
        Ok(delay)
    }

    fn prepare_interpreter(&self, env: &Environment<'_>, clock: &Clock, enabled: bool) {
        if enabled
            && self.run.authority.intent() == Intent::Running
            && self.synced
            && !self.detaching
            && self.stopping.is_none()
            && self.run.backoff.is_empty()
            && clock
                .bounds_ms()
                .is_ok_and(|(_, high)| high < env.binding.terms().expires_ms)
        {
            env.signer.prewarm();
        } else {
            env.signer.discard_spare();
        }
    }

    // The feed always starts with Offline -> Sync -> Book. An audit that
    // finishes before Book would classify a healthy restart as StaleMarket
    // and cancel every resting order before diff_orders can compare them.
    pub(super) async fn warm_carry(&mut self, now: i64) -> Result<()> {
        let run = &self.run;
        let terms = run.authority.binding().terms();
        if run.ledger.carry_capital().is_none()
            || run.ledger.active().next().is_none()
            || run
                .ledger
                .active()
                .any(|o| o.phase != Phase::Open || o.oid.is_none())
            || !run.backoff.is_empty()
            || run.preparing.is_some()
            || run.last_sync <= 0
            || now < run.last_sync
        {
            return Ok(());
        }
        // A long detach makes the old snapshot unusable for trading. The
        // initial book may still be awaited before a new account audit.
        let budget = (terms.expires_ms - terms.cleanup_ms - now).clamp(0, 15_000);
        let until = Instant::now() + Duration::from_millis(budget as u64);
        while self.book.is_none()
            && self.run.withdrawals.is_empty()
            && self.run.authority.intent() == Intent::Running
            && matches!(self.run.alarm.as_deref(), None | Some("feed_offline"))
            && Instant::now() < until
        {
            let pause = until
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(100));
            if self.wait(sleep(pause)).await?.is_none() {
                break;
            }
        }
        Ok(())
    }

    pub(super) async fn operate(
        &mut self,
        mut cycle: impl AsyncFnMut(&mut Self) -> Result<Duration>,
    ) -> Result<()> {
        let mut next = Instant::now();
        let mut earliest_event = next;
        let mut normal = false;
        loop {
            if self.detach_requested() {
                return Ok(());
            }
            if let Some(t) = self.stopping {
                if self.run.ledger.active().next().is_none() {
                    return Ok(());
                }
                if t.elapsed() >= Duration::from_secs(90) {
                    return Err("cleanup incomplete; unresolved orders may still fill".into());
                }
            }
            if !self.wake && Instant::now() < next {
                let pause = next
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(250));
                // Only shorten ordinary idle time. Never bypass probe, alarm,
                // cleanup or rate-limit backoff. A notification is not proof.
                if normal
                    && Instant::now() >= earliest_event
                    && let Some(mut rx) = self.changes.take()
                {
                    let event = self
                        .wait(async {
                            tokio::select! {
                                _=sleep(pause)=>false,
                                msg=rx.recv()=>msg.is_some(),
                            }
                        })
                        .await?;
                    if !rx.is_closed() {
                        self.changes = Some(rx);
                    }
                    if event == Some(true) && self.budget_wait(RequestWork::Audit).is_zero() {
                        self.wake = true;
                        earliest_event = Instant::now() + EVENT_INTERVAL;
                    }
                } else {
                    self.wait(sleep(pause)).await?;
                }
                if self.detaching {
                    return Ok(());
                }
                continue;
            }
            self.wake = false;
            // The new audit covers changes that arrived before it started.
            // A later change remains queued and vetoes a stale new order.
            if let Some(rx) = self.changes.as_mut() {
                let _ = rx.try_recv();
            }
            let delay = cycle(self).await?;
            normal = delay == NORMAL_DELAY
                && self.run.alarm.is_none()
                && self.run.backoff.is_empty()
                && self.run.authority.intent() == Intent::Running
                && self.stopping.is_none();
            next = Instant::now() + delay;
        }
    }
}

pub(super) fn parse_options(
    mode: &str,
    mut args: impl Iterator<Item = String>,
) -> Result<(Option<u16>, bool)> {
    let mut port = None;
    let mut headless = false;
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--monitor" if port.is_some() => return Err("duplicate --monitor".into()),
            "--monitor" => {
                let value = args.next().ok_or("missing monitor port")?;
                port = Some(value.parse::<u16>().map_err(|_| "invalid monitor port")?);
            }
            "--headless" if mode != "restart" => {
                return Err("--headless is only allowed with live restart".into());
            }
            "--headless" if headless => return Err("duplicate --headless".into()),
            "--headless" => headless = true,
            _ => return Err("unexpected live option".into()),
        }
    }
    if !matches!(mode, "preview" | "approve" | "restart") {
        return Err("invalid live command".into());
    }
    Ok((port, headless))
}

pub async fn launch(mut args: impl Iterator<Item = String>, hosted: bool) -> Result<()> {
    let mode = args
        .next()
        .ok_or("live requires preview, approve, restart or policy")?;
    let path = PathBuf::from(args.next().ok_or("missing local configuration")?);
    if !hosted && mode == "policy" {
        return Config::request_policy(&path, &args.collect::<Vec<_>>());
    }
    let (port, headless) = if hosted {
        if mode != "restart" || args.next().is_some() || io::stdin().is_terminal() {
            return Err("hosted live requires restart CONFIG and a parent-owned stdin pipe".into());
        }
        (Some(0), true)
    } else {
        parse_options(&mode, args)?
    };
    let cfg = Config::read(&path)?;
    let binding = cfg.binding()?;
    if mode == "preview" {
        let ledger = cfg.opening(wall())?;
        cfg.show(&binding, &ledger);
        println!("Offline preview of opening configuration only. No account check or grant.");
        return Ok(());
    }
    if mode == "approve" && !io::stdin().is_terminal() {
        return Err("approval requires a terminal".into());
    }
    let signer = Signer::new(&cfg.python, &cfg.bridge, &cfg.agent, &cfg.account)?;
    let root = std::env::current_exe()?
        .parent()
        .ok_or("executable directory unavailable")?
        .join("live-state");
    let _locks = Ownership::acquire(&root, &cfg)?;
    let scope = cfg.scope();
    let path_db = root.join(format!("{scope}.sqlite"));
    if (mode == "restart"
        || matches!(
            binding.strategy_version(),
            grid_engine::range::VERSION | grid_engine::carry::VERSION
        ))
        && !path_db.is_file()
    {
        return Err("no trusted prior session".into());
    }
    let db = Store::open(&path_db, &scope)?;
    let venue = Venue::new(cfg.network)?;
    let mut detach = headless.then(|| grid_api::hosted::detach_on_eof(io::stdin()));
    let (market, clock) = tokio::select! {
        biased;
        _ = wait_for_detach(&mut detach) => return Ok(()),
        setup = async { tokio::try_join!(venue.market(), venue.clock()) } => setup?,
    };
    let now = clock.bounds_ms()?.1;
    let mut upgraded = false;
    let (seq, run) = if let Some(record) = db.latest()? {
        let mut run: Session =
            serde_json::from_slice(&record.state).map_err(|_| "invalid live checkpoint")?;
        run.recover_preparation()?;
        let old = run.authority.binding();
        if old.network() != binding.network()
            || old.account_sha256() != binding.account_sha256()
            || old.config_sha256() != binding.config_sha256()
            || run.ledger.limits() != &cfg.limits
        {
            return Err(
                "immutable strategy or signer mismatch; reconcile previous ledger first".into(),
            );
        }
        if old.strategy_version() != binding.strategy_version() {
            if Config::read(&path)?.binding()? != binding {
                return Err("configuration changed".into());
            }
            if binding.strategy_version() == grid_engine::carry::VERSION {
                if mode != "restart" {
                    return Err("Carry requires V3 restart".into());
                }
                run.activate_carry(&binding, now)?;
            } else {
                run.authority.adopt_range(&binding, now)?;
                run.activate_range()?;
            }
            run.check_strategy()?;
            upgraded = true;
        } else if mode == "approve" {
            run.authority = cfg.approve(&binding, &clock, &run.ledger, &path)?;
        } else if old != &binding
            || !cfg.terms.allow_restart
            || run.authority.intent() == Intent::Stopped
        {
            return Err("restart not granted".into());
        }
        (record.seq, run)
    } else {
        if mode != "approve" {
            return Err("missing approval".into());
        }
        if matches!(
            binding.strategy_version(),
            grid_engine::range::VERSION | grid_engine::carry::VERSION
        ) {
            return Err("V3 migration requires the existing H ledger".into());
        }
        let ledger = cfg.opening(now)?;
        let auth = cfg.approve(&binding, &clock, &ledger, &path)?;
        (0, Session::new(auth, ledger, now))
    };
    let model = run.model(&market)?;
    let monitor = match port {
        Some(p) => Some(
            grid_api::monitor::start(
                p,
                &path_db,
                &scope,
                headless,
                hosted,
                cfg.network,
                market.coin.clone(),
            )
            .await?,
        ),
        None => None,
    };
    let (tx, ticks) = mpsc::channel(32);
    let (cmd, commands) = mpsc::channel(8);
    let (events, changes) = mpsc::channel(1);
    let mut driver = Driver {
        run,
        model,
        db,
        seq,
        ticks,
        commands,
        changes: Some(changes),
        detach,
        detaching: false,
        monitor,
        archive: Default::default(),
        book: None,
        synced: false,
        revision: 0,
        verified: None,
        external: None,
        stopping: None,
        wake: false,
        recovery_probe: None,
        next_work: None,
    };
    driver.save(
        if upgraded && binding.strategy_version() == grid_engine::carry::VERSION {
            "carry_v3_upgrade"
        } else if upgraded {
            "range_v3_upgrade"
        } else {
            "start"
        },
    )?;
    if hosted {
        let monitor = driver
            .monitor
            .as_ref()
            .ok_or("hosted monitor unavailable")?;
        grid_api::hosted::announce(monitor.host(), "live", driver.seq)?;
    }
    eprintln!(
        "hype-grid {} live checkpoint restored: seq={seq}",
        env!("CARGO_PKG_VERSION")
    );
    let previous = driver.run.ledger.last_close();
    let elapsed = clock.now_ms()? / BAR_MS - previous / BAR_MS;
    if previous > 0 && elapsed > grid_engine::MAX_CHECKPOINT_AGE_MS / BAR_MS {
        let count = grid_engine::CHECKPOINT_BARS + usize::try_from(elapsed)?;
        let history = tokio::select! {
            biased;
            _ = wait_for_detach(&mut driver.detach) => return Ok(()),
            result = venue.candles(&market, count, &clock) => result,
        };
        if let Ok(bars) = history {
            driver.tick(Tick::Sync(bars, clock.bounds_ms()?.1))?;
        } else {
            driver.inhibit("history_conflict_or_gap", true)?;
        }
    }
    if !headless && io::stdin().is_terminal() {
        println!(
            "Local controls: status | pause | resume | stop | revoke. Ctrl+C requests stop and cleanup."
        );
        std::thread::spawn(move || {
            for line in io::stdin()
                .lock()
                .lines()
                .map_while(std::result::Result::ok)
            {
                if cmd.blocking_send(line.trim().to_owned()).is_err() {
                    break;
                }
            }
        });
    }
    let client = venue.account(&market, &cfg.account)?;
    let env = Environment {
        client,
        venue: &venue,
        market: &market,
        cfg: &cfg,
        path: &path,
        binding,
        signer,
    };
    let ingest = tokio::spawn(feed::stream(cfg.network, tx));
    let notifications = tokio::spawn(changes::stream(
        cfg.network,
        cfg.account.clone(),
        market.coin.clone(),
        events,
    ));
    let mut clock = clock;
    let mut sampled = Instant::now();
    let res = async {
        if mode == "restart" {
            driver.warm_carry(clock.bounds_ms()?.1).await?;
        }
        driver
            .operate(async |d| d.next_cycle(&env, &mut clock, &mut sampled).await)
            .await
    }
    .await;
    notifications.abort();
    ingest.abort();
    let _ = notifications.await;
    let _ = ingest.await;
    if res.is_err() {
        eprintln!(
            "Writer stopped. Verify resting orders independently. {}",
            driver.status(wall())
        );
    }
    res
}
