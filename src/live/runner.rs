use super::*;

const NORMAL_DELAY: Duration = Duration::from_secs(8);
const EVENT_INTERVAL: Duration = Duration::from_secs(2);

impl Driver {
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
        let candidates = self.run.withdrawals.clone();
        for id in candidates {
            if matches!(permission, Access::ReadOnly(_)) {
                break;
            }
            if !self
                .run
                .ledger
                .order(&id)
                .is_some_and(|o| o.phase == Phase::Open)
            {
                continue;
            }
            // A missing or stale order must not starve the next verified cancel.
            if let Some(i) = self.run.withdrawals.iter().position(|v| *v == id) {
                self.run.withdrawals.rotate_left(i + 1);
            }
            let Some(status) = self
                .wait(env.client.order_status(OrderId::Cloid(&id)))
                .await?
            else {
                return Ok(());
            };
            if let Ok(s) = status
                && s.state == OrderState::Open
                && self.run.withdrawals.contains(&id)
            {
                let now = clock.bounds_ms()?.1;
                if !matches!(
                    self.run.access(b, now, self.fresh(now)),
                    Access::ReadOnly(_)
                ) && now < terms.expires_ms - 1
                {
                    let before = self.run.ledger.clone();
                    let action = self
                        .run
                        .cancel(env.market, &env.cfg.account, &id, &s.order)?;
                    let p = self.run.reserve(id, action, now, terms.expires_ms - 1)?;
                    return self
                        .dispatch(env, clock, p, before, self.run.queue.clone())
                        .await;
                }
            }
        }
        // A restored expired placement gets an immediate read-only audit once
        // market sync has finished. Never retry the original exchange write.
        let expired = self.run.expired_placement(clock.bounds_ms()?.0).is_some();
        let recovery_due = expired
            && self.synced
            && self
                .recovery_probe
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(60));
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
        let job = audit::collect(
            &env.client,
            env.market,
            clock,
            self.run.ledger.clone(),
            self.run.started,
            self.run.cancel_deadlines.clone(),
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
                if err.downcast_ref::<hype_grid::venue::VenueError>()
                    == Some(&hype_grid::venue::VenueError::MissingOrder) =>
            {
                if expired && self.synced && self.revision == revision {
                    return self.verify_absence(env, clock, revision).await;
                }
                return self.inhibit("order_evidence_missing", true);
            }
            Ok(Err(err))
                if err.downcast_ref::<hype_grid::venue::VenueError>()
                    == Some(&hype_grid::venue::VenueError::UnknownOrder) =>
            {
                return self.inhibit("order_evidence_missing", true);
            }
            _ => return self.inhibit("account_evidence_missing", true),
        };
        if revision != self.revision {
            return Ok(());
        }
        let snap = proof.snapshot;
        if self.run.audit(env.market, &proof.evidence).is_err() {
            return self.inhibit("fill_conflict", true);
        }
        self.run
            .confirm_open_cancels(&proof.evidence, proof.observed)?;
        if let Some(totals) = self.external.take() {
            self.run.accept_external(&snap, totals)?;
            self.save("external_review")?;
        }
        if self.run.confirm(&snap, proof.observed).is_err() {
            self.inhibit("account_not_balanced", true)?;
            return self.save("unverified");
        }
        self.verified = Some(snap.account.clone());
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
            self.run.retarget(env.market, &self.model, &snap, book)?;
        }
        let before = self.run.ledger.clone();
        let queue = self.run.queue.clone();
        let mut until = terms.expires_ms - 1;
        let prepared = if let Some(o) = self.run.cancellation(access) {
            let row = snap
                .open
                .iter()
                .find(|r| Some(r.oid) == o.oid)
                .ok_or(Risk::Ownership)?;
            let action = self.run.cancel(env.market, &env.cfg.account, &o.id, row)?;
            Some((o.id, action))
        } else if access == Access::Trading
            && self.run.withdrawals.is_empty()
            && proof.capacity > 0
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
            if !Venue::placement_headroom() {
                // Keep the verified snapshot and queue. No speculative order,
                // durable nonce or signed bytes when the next recheck cannot fit.
                return self.save("audit");
            }
            until = (until - terms.cleanup_ms).min((now / BAR_MS + 1) * BAR_MS - 1);
            if until - now < 1000 {
                None
            } else {
                self.run.place(
                    env.market,
                    &self.model,
                    &snap,
                    self.book.ok_or(Risk::Stale)?,
                )?
            }
        } else {
            self.run.alarm.get_or_insert_with(|| {
                if proof.capacity == 0 {
                    "address_limit".into()
                } else {
                    format!("{access:?}")
                }
            });
            None
        };
        if let Some((id, action)) = prepared {
            let p = self.run.reserve(id, action, now, until)?;
            self.dispatch(env, clock, p, before, queue).await?;
        } else {
            self.save("audit")?;
        }
        Ok(())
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
                Err(_) => {
                    self.inhibit("clock_unavailable", true)?;
                    return Ok(Duration::from_secs(10));
                }
            }
        }
        if self.detach_requested() {
            return Ok(Duration::ZERO);
        }
        if let Err(e) = self.cycle(env, clock).await {
            if e.downcast_ref::<hype_grid::venue::VenueError>().is_some() {
                self.inhibit("venue_unavailable", true)?;
            } else {
                return Err(e);
            }
        }
        let delay = if !self.run.backoff.is_empty()
            || (!self.run.withdrawals.is_empty() && self.run.alarm.is_none())
        {
            Duration::from_secs(1)
        } else if matches!(
            self.run.alarm.as_deref(),
            Some("not_sent_signer" | "not_sent_account_read" | "not_sent_signer_budget")
        ) {
            Duration::from_secs(20)
        } else if self.run.alarm.is_some() || !Venue::audit_headroom() {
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
                    if event == Some(true) && Venue::audit_headroom() {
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

pub(crate) fn detach_on_eof(mut input: impl io::Read + Send + 'static) -> oneshot::Receiver<()> {
    let (tx, rx) = oneshot::channel();
    std::thread::spawn(move || {
        // The pipe only controls lifetime. Never decode or execute its contents.
        let mut buffer = [0; 1024];
        while let Ok(1..) = input.read(&mut buffer) {}
        let _ = tx.send(());
    });
    rx
}

pub(crate) async fn launch(mut args: impl Iterator<Item = String>, hosted: bool) -> Result<()> {
    let mode = args
        .next()
        .ok_or("live requires preview, approve or restart")?;
    let path = PathBuf::from(args.next().ok_or("missing local configuration")?);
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
    if mode == "restart" && !path_db.is_file() {
        return Err("no trusted prior session".into());
    }
    let db = Store::open(&path_db, &scope)?;
    let venue = Venue::new(cfg.network)?;
    let mut detach = headless.then(|| detach_on_eof(io::stdin()));
    let (market, clock) = tokio::select! {
        biased;
        _ = wait_for_detach(&mut detach) => return Ok(()),
        setup = async { tokio::try_join!(venue.market(), venue.clock()) } => setup?,
    };
    let now = clock.bounds_ms()?.1;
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
        if mode == "approve" {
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
        let ledger = cfg.opening(now)?;
        let auth = cfg.approve(&binding, &clock, &ledger, &path)?;
        (0, Session::new(auth, ledger, now))
    };
    let model = run.model(&market)?;
    let monitor = match port {
        Some(p) => Some(
            crate::monitor::start(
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
    };
    driver.save("start")?;
    if hosted {
        let monitor = driver
            .monitor
            .as_ref()
            .ok_or("hosted monitor unavailable")?;
        crate::announce(monitor.host(), "live", driver.seq)?;
    }
    eprintln!(
        "hype-grid {} live checkpoint restored: seq={seq}",
        env!("CARGO_PKG_VERSION")
    );
    let previous = driver.run.ledger.last_close();
    let elapsed = clock.now_ms()? / BAR_MS - previous / BAR_MS;
    if previous > 0 && elapsed > hype_grid::MAX_CHECKPOINT_AGE_MS / BAR_MS {
        let count = hype_grid::CHECKPOINT_BARS + usize::try_from(elapsed)?;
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
    let res = driver
        .operate(async |d| d.next_cycle(&env, &mut clock, &mut sampled).await)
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
