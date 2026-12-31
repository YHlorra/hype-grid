use super::*;
mod batch;
mod batch_recovery;
use grid_engine::{
    WARMUP,
    authority::{Preview, Terms},
    market::mainnet_fixture,
    simulation::{Assumption, Simulation, synthetic},
};
use grid_exchange::venue::{Book as Quote, Fees};
use rust_decimal::dec;
use std::fs;

struct Fixture(PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap()
    }
}
fn test_driver() -> (Fixture, Driver, Binding, Snapshot) {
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
    let auth = Preview::new(binding.clone(), t)
        .unwrap()
        .approve(&binding, t)
        .unwrap();
    let mut sim = Simulation::demo(Assumption::Normal);
    for i in 0..=WARMUP {
        sim.advance(synthetic(i as u64)).unwrap();
    }
    let ledger = sim.paper.ledger;
    assert_eq!(ledger.active().count(), 8);
    let snap = Snapshot {
        account: ledger.simulated_account(),
        open: vec![],
        fees: Fees {
            maker: dec!(0.0004),
            taker: dec!(0.0007),
            referral_discount: dec!(0),
        },
    };
    let mut run = Session::new(auth, ledger, t);
    run.history = sim.model.history().iter().cloned().collect();
    run.checkpoint = String::from_utf8(sim.model.checkpoint().unwrap()).unwrap();
    run.last_sync = t;
    run.expected_cash = snap.account.total_cash;
    run.expected_hype = snap.account.total_hype;
    run.confirm(&snap, t).unwrap();
    let mut random = [0; 8];
    getrandom::fill(&mut random).unwrap();
    let root =
        std::env::temp_dir().join(format!("hype-grid-driver-{}", u64::from_le_bytes(random)));
    fs::create_dir(&root).unwrap();
    let db = Store::open(&root.join("local.sqlite"), "offline").unwrap();
    let mid = sim.model.signal().unwrap().close;
    let d = Driver {
        db,
        run,
        model: sim.model,
        seq: 0,
        ticks: mpsc::channel(2).1,
        commands: mpsc::channel(2).1,
        changes: None,
        detach: None,
        detaching: false,
        monitor: None,
        archive: Default::default(),
        book: Some(Book {
            bid: mid - dec!(0.001),
            ask: mid + dec!(0.001),
            at: t,
        }),
        synced: true,
        verified: Some(snap.account.clone()),
        revision: 0,
        wake: false,
        recovery_probe: None,
        next_work: None,
        external: None,
        stopping: None,
    };
    (Fixture(root), d, binding, snap)
}
fn crash(at: i64) -> Tick {
    Tick::Book(Quote {
        bid: dec!(49.999),
        ask: dec!(50.001),
        time: at,
    })
}

#[test]
fn headless_is_restart_only_and_independent_of_monitor_order() {
    let parse = |mode, options: &str| {
        runner::parse_options(mode, options.split_whitespace().map(str::to_owned))
    };
    for mode in ["preview", "approve"] {
        assert_eq!(
            parse(mode, "--headless").unwrap_err().to_string(),
            "--headless is only allowed with live restart"
        );
    }
    assert_eq!(
        parse("approve", "--monitor 9000").unwrap(),
        (Some(9000), false)
    );
    assert_eq!(parse("restart", "").unwrap(), (None, false));
    assert_eq!(parse("restart", "--headless").unwrap(), (None, true));
    for options in ["--headless --monitor 0", "--monitor 0 --headless"] {
        assert_eq!(parse("restart", options).unwrap(), (Some(0), true));
    }
    for options in [
        "--headless --headless",
        "--monitor 0 --headless --monitor 1",
        "--monitor",
        "--monitor --headless",
        "--monitor -1",
        "--monitor 65536",
        "--monitor invalid",
        "--headless --unknown",
        "--monitor 0 extra",
    ] {
        assert!(parse("restart", options).is_err(), "{options}");
    }
}

#[tokio::test]
async fn headless_pipe_eof_wakes_idle_driver_without_stopping_or_withdrawing() {
    use std::io::Write;

    let (dir, mut d, _, _) = test_driver();
    let (_market, ticks) = mpsc::channel(1);
    d.ticks = ticks;
    let (input, mut writer) = io::pipe().unwrap();
    d.detach = Some(grid_api::hosted::detach_on_eof(input));
    d.save("start").unwrap();
    let before = d.run.ledger.clone();
    writer.write_all(b"pause\nstop\nrevoke\n\xff").unwrap();
    let mut cycles = 0;
    {
        let mut operation = std::pin::pin!(d.operate(async |_| {
            cycles += 1;
            Ok(Duration::from_secs(12))
        }));
        assert!(futures_util::poll!(&mut operation).is_pending());
        let start = Instant::now();
        drop(writer);
        timeout(Duration::from_millis(250), operation)
            .await
            .unwrap()
            .unwrap();
        assert!(start.elapsed() < Duration::from_millis(250));
    }
    assert_eq!(cycles, 1);
    assert!(d.detaching && d.wake && d.stopping.is_none());
    assert_eq!(d.run.authority.intent(), Intent::Running);
    assert!(d.run.withdrawals.is_empty());
    assert_eq!(d.run.ledger, before);
    drop(d);
    let store = Store::open(&dir.0.join("local.sqlite"), "offline").unwrap();
    let saved: Session = serde_json::from_slice(&store.latest().unwrap().unwrap().state).unwrap();
    assert_eq!(saved.authority.intent(), Intent::Running);
    assert!(saved.withdrawals.is_empty());
    assert_eq!(saved.ledger, before);
}

#[tokio::test]
async fn headless_read_error_also_detaches() {
    struct BrokenPipe;
    impl io::Read for BrokenPipe {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::ErrorKind::BrokenPipe.into())
        }
    }
    timeout(
        Duration::from_secs(1),
        grid_api::hosted::detach_on_eof(BrokenPipe),
    )
    .await
    .unwrap()
    .unwrap();
}

#[tokio::test]
async fn queued_detach_prevents_the_first_cycle() {
    let (_dir, mut d, _, _) = test_driver();
    let (tx, rx) = oneshot::channel();
    d.detach = Some(rx);
    tx.send(()).unwrap();
    d.operate(async |_| panic!("cycle started after EOF"))
        .await
        .unwrap();
    assert!(d.detaching && d.wake);
    assert_eq!(d.run.authority.intent(), Intent::Running);
    assert!(d.run.withdrawals.is_empty());
}

#[tokio::test]
async fn detach_interrupts_preparation_and_prevents_further_work() {
    let (_dir, mut d, _, _) = test_driver();
    let (_market, ticks) = mpsc::channel(1);
    d.ticks = ticks;
    let (tx, rx) = oneshot::channel();
    d.detach = Some(rx);
    let mut completed = false;
    let job = async {
        tx.send(()).unwrap();
        tokio::task::yield_now().await;
        completed = true;
    };
    assert!(d.prepare(job, d.revision).await.unwrap().is_none());
    assert!(d.detaching && d.wake && !completed);
    assert!(
        d.prepare(std::future::ready(()), d.revision)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn detach_allows_in_flight_write_to_finish() {
    let (_dir, mut d, _, _) = test_driver();
    let (_market, ticks) = mpsc::channel(1);
    d.ticks = ticks;
    let (tx, rx) = oneshot::channel();
    d.detach = Some(rx);
    let receipt = d
        .during(async {
            tx.send(()).unwrap();
            tokio::task::yield_now().await;
            Outcome::Resting(7)
        })
        .await
        .unwrap();
    assert_eq!(receipt, Outcome::Resting(7));
    assert!(d.detaching && d.wake);
    assert_eq!(d.run.authority.intent(), Intent::Running);
    assert!(d.run.withdrawals.is_empty());
}

#[test]
fn unchanged_grid_keeps_queue_priority_then_only_owned_bids_are_withdrawn() {
    let (_dir, mut d, b, s) = test_driver();
    let m = mainnet_fixture();
    let at = d.run.last_sync;
    d.run.retarget(&m, &d.model, &s, d.book.unwrap()).unwrap();
    assert!(!d.run.reset && d.run.withdrawals.is_empty() && d.run.queue.is_empty());
    assert!(d.run.cancellation(Access::Trading).is_none());
    d.tick(crash(at + 1)).unwrap();
    assert_eq!(d.run.withdrawals.len(), 4);
    assert!(
        d.run
            .withdrawals
            .iter()
            .all(|id| d.run.ledger.order(id).unwrap().side == Side::Buy)
    );
    let db = d.db.latest().unwrap().unwrap();
    let mut state: Session = serde_json::from_slice(&db.state).unwrap();
    assert!(state.ledger.halted() && !state.ledger.released());
    assert_eq!(state.withdrawals, d.run.withdrawals);
    assert_ne!(state.access(&b, at + 2, true), Access::Trading);
    d.control("pause").unwrap();
    assert_eq!(d.run.withdrawals.len(), 8);
    d.control("resume").unwrap();
    assert_ne!(d.run.access(&b, at + 2, true), Access::Trading);
    d.control("stop").unwrap();
    d.control("resume").unwrap();
    assert_eq!(d.run.authority.intent(), Intent::Stopped);
}

#[tokio::test]
async fn pause_while_waiting_for_signer_invalidates_unsent_and_survives_restart() {
    let (_dir, mut d, b, mut snap) = test_driver();
    let m = mainnet_fixture();
    let at = d.run.last_sync;
    let (tx, ticks) = mpsc::channel(2);
    d.ticks = ticks;
    let (cmd, commands) = mpsc::channel(2);
    d.commands = commands;
    for o in d.run.ledger.active().cloned().collect::<Vec<_>>() {
        d.run
            .ledger
            .terminal(&o.id, o.oid.unwrap(), o.filled)
            .unwrap();
    }
    snap.account = d.run.ledger.simulated_account();
    let before = d.run.ledger.clone();
    let (id, a) = d
        .run
        .place(&m, &d.model, &snap, d.book.unwrap())
        .unwrap()
        .unwrap();
    let p = d.run.reserve(id.clone(), a, at, at + 5000).unwrap();
    d.verified = None;
    d.run.preparing = Some(vec![p.id.clone()]);
    d.save("preparing").unwrap();
    let mut interrupted: Session =
        serde_json::from_slice(&d.db.latest().unwrap().unwrap().state).unwrap();
    interrupted.recover_preparation().unwrap();
    assert_eq!(interrupted.ledger.active().count(), 0);
    assert!(interrupted.backoff.is_empty());
    d.run.preparing = None;
    d.save("intent").unwrap();
    let mut uncertain: Session =
        serde_json::from_slice(&d.db.latest().unwrap().unwrap().state).unwrap();
    uncertain.recover_preparation().unwrap();
    assert_eq!(uncertain.ledger.order(&p.id).unwrap().phase, Phase::Unknown);
    assert!(uncertain.backoff.contains_key(&p.id));
    let mut denied: Session =
        serde_json::from_slice(&d.db.latest().unwrap().unwrap().state).unwrap();
    denied.outcome(&p, Outcome::RejectedPause).unwrap();
    let mut recovered: Session =
        serde_json::from_slice(&serde_json::to_vec(&denied).unwrap()).unwrap();
    assert_eq!(recovered.authority.intent(), Intent::Paused);
    assert_eq!(recovered.ledger.active().count(), 0);
    assert!(recovered.backoff.is_empty() && recovered.queue.is_empty());
    recovered.confirm(&snap, at + 1).unwrap();
    assert_ne!(recovered.access(&b, at + 2, true), Access::Trading);
    let revision = d.revision;
    assert!(d.final_check(&b, &p.to_batch(), at + 1, revision, Some(&snap.account)));
    assert!(!d.final_check(&b, &p.to_batch(), at + 5000, revision, Some(&snap.account)));
    cmd.send("pause".into()).await.unwrap();
    tx.send(crash(at + 2)).await.unwrap();
    d.during(std::future::ready(())).await.unwrap();
    assert!(!d.final_check(&b, &p.to_batch(), at + 3, revision, Some(&snap.account)));
    d.run.unsent(&p, &before, Default::default()).unwrap();
    d.save("not_sent").unwrap();
    let saved: Session = serde_json::from_slice(&d.db.latest().unwrap().unwrap().state).unwrap();
    assert_eq!(saved.authority.intent(), Intent::Paused);
    assert!(saved.ledger.halted());
    assert_eq!(saved.ledger.order(&id).unwrap().phase, Phase::Closed);
    assert!(saved.ledger.active().next().is_none());
}

#[test]
fn long_outage_requires_full_checkpoint_overlap_and_rebuilds_without_dispatch() {
    let (_dir, mut d, _, _) = test_driver();
    let bars = (0..=WARMUP as u64 + 145).map(synthetic).collect::<Vec<_>>();
    let end = bars.last().unwrap().close_ms();
    assert_eq!(d.run.sync(&mut d.model, &bars[1..], end), Err(Risk::Stale));
    let mut continuous = d.model.clone();
    for bar in &bars[WARMUP + 1..] {
        continuous.push(bar.clone(), bar.close_ms()).unwrap();
    }
    d.run.sync(&mut d.model, &bars, end).unwrap();
    assert_eq!(d.model, continuous);
    assert_eq!(d.run.withdrawals.len(), 8);
    assert!(d.run.queue.is_empty());
    assert!(!d.run.ledger.released());
}
#[test]
fn support_bid_survives_final_check_and_audit_but_not_restart() {
    use grid_engine::ledger::{Limits, Purpose};
    let (_dir, mut d, binding, mut snap) = test_driver();
    let m = mainnet_fixture();
    let at = d.run.last_sync;
    let book = d.book.unwrap();
    let signal = d.model.signal().unwrap();
    d.run.ledger = Ledger::new_live(
        "offline:support".into(),
        Limits {
            cash: dec!(120),
            ..Limits::simulation()
        },
        vec![],
    )
    .unwrap();
    d.run.ledger.observe(signal, true, false).unwrap();
    snap.account = d.run.ledger.simulated_account();
    d.run.expected_cash = snap.account.total_cash;
    d.run.expected_hype = snap.account.total_hype;
    let (id, action) = d.run.place(&m, &d.model, &snap, book).unwrap().unwrap();
    assert_eq!(d.run.ledger.order(&id).unwrap().purpose, Purpose::Support);
    let pending = d.run.reserve(id.clone(), action, at, at + 5000).unwrap();
    assert!(d.final_check(
        &binding,
        &pending.to_batch(),
        at + 1,
        d.revision,
        Some(&snap.account)
    ));
    let (tx, rx) = mpsc::channel(1);
    d.changes = Some(rx);
    tx.try_send(()).unwrap();
    assert!(!d.final_check(
        &binding,
        &pending.to_batch(),
        at + 1,
        d.revision,
        Some(&snap.account)
    ));
    d.changes = None;
    let mut held = snap.account.clone();
    held.free_cash = dec!(10);
    assert!(!d.final_check(
        &binding,
        &pending.to_batch(),
        at + 1,
        d.revision,
        Some(&held)
    ));
    d.run.outcome(&pending, Outcome::Resting(7)).unwrap();
    snap.account = d.run.ledger.simulated_account();
    d.run.confirm(&snap, at + 2).unwrap();
    assert!(d.run.withdrawals.is_empty());
    assert!(d.run.ledger.available(&snap.account).unwrap().gap > dec!(10));
    let mut restored: Session =
        serde_json::from_slice(&serde_json::to_vec(&d.run).unwrap()).unwrap();
    restored.recover_preparation().unwrap();
    assert_eq!(restored.withdrawals, std::slice::from_ref(&id));
    assert!(restored.reset && restored.queue.is_empty());
    restored.ledger.terminal(&id, 7, dec!(0)).unwrap();
    snap.account = restored.ledger.simulated_account();
    restored.queue_risk(false);
    restored.retarget(&m, &d.model, &snap, book).unwrap();
    assert!(restored.queue.is_empty());
    d.tick(crash(at + 3)).unwrap();
    assert_eq!(d.run.withdrawals, [id]);
}

#[test]
fn manual_hold_reclaims_reserve_without_touching_asks() {
    let (_dir, mut d, _, mut s) = test_driver();
    s.account.manual_buys = dec!(0.5);
    s.account.manual_cost = dec!(40);
    s.account.free_cash -= dec!(40);
    s.fees.taker = dec!(0.0004);
    let gap = d.run.ledger.available(&s.account).unwrap().gap;
    assert!(gap > dec!(39));
    d.run.confirm(&s, d.run.last_sync + 1).unwrap();
    assert_eq!(d.run.withdrawals.len(), 1);
    let retired = d.run.ledger.order(&d.run.withdrawals[0]).unwrap();
    assert_eq!(retired.side, Side::Buy);
    assert_eq!(d.run.ledger.available(&s.account).unwrap().gap, gap);
}
fn evidence(d: &Driver) -> grid_engine::reconcile::Evidence {
    use grid_exchange::venue::{OpenOrder, OrderStatus};
    let at = d.run.last_sync;
    grid_engine::reconcile::Evidence {
        market: mainnet_fixture(),
        start_ms: at,
        end_ms: at + 20_000,
        statuses: d
            .run
            .ledger
            .active()
            .map(|o| OrderStatus {
                order: OpenOrder {
                    oid: o.oid.unwrap(),
                    cloid: Some(o.id.clone()),
                    side: o.side,
                    price: o.price,
                    qty: o.qty,
                    remaining: o.remaining(),
                    time: o.created,
                },
                state: OrderState::Open,
                time: at,
            })
            .collect(),
        fills: Ok(vec![]),
    }
}
#[test]
fn lost_rejection_receipt_pauses_and_withdraws_only_for_hard_rejections() {
    use grid_engine::ledger::{Due, Purpose};

    for state in [OrderState::Rejected, OrderState::RejectedPause] {
        let (_dir, mut d, binding, mut snap) = test_driver();
        let m = mainnet_fixture();
        let now = d.run.last_sync;
        let mut facts = evidence(&d);
        // Replace one bid and lose the HTTP receipt while the other orders stay open.
        let status = facts
            .statuses
            .iter_mut()
            .find(|s| s.order.side == Side::Buy)
            .unwrap();
        let row = &mut status.order;
        d.run
            .ledger
            .terminal(row.cloid.as_deref().unwrap(), row.oid, dec!(0))
            .unwrap();
        snap.account = d.run.ledger.simulated_account();
        d.run.reset = false;
        d.run.queue.push_back(Due {
            side: row.side,
            price: row.price,
            qty: row.qty,
            time: now,
            purpose: Purpose::Grid.into(),
        });
        let (id, action) = d
            .run
            .place(&m, &d.model, &snap, d.book.unwrap())
            .unwrap()
            .unwrap();
        let pending = d.run.reserve(id.clone(), action, now, now + 5000).unwrap();
        d.run.outcome(&pending, Outcome::Unknown).unwrap();
        assert_eq!(d.run.ledger.order(&id).unwrap().phase, Phase::Unknown);
        assert!(d.run.backoff.contains_key(&id));
        row.oid = 700;
        row.cloid = Some(id.clone());
        status.state = state;
        status.time = now + 1;
        d.run.audit(&m, &facts).unwrap();
        assert_eq!(d.run.ledger.order(&id).unwrap().phase, Phase::Closed);
        assert!(d.run.backoff.is_empty());
        if state == OrderState::RejectedPause {
            assert_eq!(d.run.alarm.as_deref(), Some("rejected_review"));
            assert_eq!(d.run.authority.intent(), Intent::Paused);
        }
        d.run.confirm(&snap, now + 2).unwrap();
        if state == OrderState::RejectedPause {
            assert_eq!(d.run.authority.intent(), Intent::Paused);
            assert_eq!(d.run.alarm.as_deref(), Some("rejected_review"));
            let active = d
                .run
                .ledger
                .active()
                .map(|o| o.id.clone())
                .collect::<Vec<_>>();
            assert!(!active.is_empty());
            assert_eq!(d.run.withdrawals, active);
            assert!(d.run.reset && d.run.queue.is_empty());
            let restored: Session =
                serde_json::from_slice(&serde_json::to_vec(&d.run).unwrap()).unwrap();
            assert_eq!(restored.authority.intent(), Intent::Paused);
            assert_eq!(restored.alarm.as_deref(), Some("rejected_review"));
            assert_eq!(restored.withdrawals, d.run.withdrawals);
            assert_eq!(
                d.run.access(&binding, now + 2, true),
                Access::CancelOnly(Block::Paused)
            );
        } else {
            assert_eq!(d.run.authority.intent(), Intent::Running);
            assert!(d.run.withdrawals.is_empty());
            assert_ne!(d.run.alarm.as_deref(), Some("rejected_review"));
            assert_eq!(d.run.access(&binding, now + 2, true), Access::Trading);
        }
    }
}

#[test]
fn filled_receipt_holds_funds_off_book_until_trades_reconcile() {
    use grid_engine::ledger::{Fill, Token};
    let (_dir, mut d, binding, mut snap) = test_driver();
    let now = d.run.last_sync;
    let m = mainnet_fixture();
    for o in d.run.ledger.active().cloned().collect::<Vec<_>>() {
        d.run
            .ledger
            .terminal(&o.id, o.oid.unwrap(), o.filled)
            .unwrap();
    }
    snap.account = d.run.ledger.simulated_account();
    let (id, action) = d
        .run
        .place(&m, &d.model, &snap, d.book.unwrap())
        .unwrap()
        .unwrap();
    let pending = d.run.reserve(id.clone(), action, now, now + 5000).unwrap();
    let held = d.run.ledger.available(&snap.account).unwrap();
    d.run.outcome(&pending, Outcome::Filled(700)).unwrap();
    d.verified = None;
    d.save("receipt").unwrap();
    let saved = d.db.latest().unwrap().unwrap();
    d.run = serde_json::from_slice(&saved.state).unwrap();
    let row: serde_json::Value =
        serde_json::from_slice(&d.db.snapshot(saved.seq).unwrap().unwrap()).unwrap();
    assert_eq!(
        row["archive"]["image"]["frame"]["orders"][0]["onBook"],
        false
    );
    assert_eq!(row["archive"]["health"]["pending"], 1);
    assert_eq!(d.run.ledger.order(&id).unwrap().phase, Phase::Reconciling);
    assert_eq!(d.run.ledger.available(&snap.account).unwrap(), held);
    assert_ne!(d.run.access(&binding, now + 1, true), Access::Trading);
    let mut e = evidence(&d);
    assert_eq!(d.run.audit(&m, &e), Err(Risk::Conflict));
    let status = &mut e.statuses[0];
    status.state = OrderState::Filled;
    status.order.remaining = dec!(0);
    assert_eq!(d.run.audit(&m, &e), Err(Risk::Uncertain));
    assert_eq!(d.run.ledger.available(&snap.account).unwrap(), held);
    let o = d.run.ledger.order(&id).unwrap();
    e.fills = Ok(vec![Fill {
        oid: 700,
        tid: 701,
        side: o.side,
        price: o.price,
        qty: o.qty,
        time: now,
        fee: dec!(0),
        token: Token::USDC,
    }]);
    d.run.audit(&m, &e).unwrap();
    assert_eq!(d.run.ledger.order(&id).unwrap().phase, Phase::Closed);
    let settled = d.run.ledger.clone();
    d.run.audit(&m, &e).unwrap();
    assert_eq!(d.run.ledger, settled);
}

#[test]
fn lost_cancel_does_not_block_another_bid_or_release_inventory() {
    let (_dir, mut d, b, snap) = test_driver();
    let now = d.run.last_sync;
    let facts = evidence(&d);
    let m = &facts.market;
    d.tick(crash(now + 1)).unwrap();
    let before = d.run.ledger.available(&snap.account).unwrap();
    for i in 0..2 {
        let order = d.run.cancellation(Access::Trading).unwrap();
        let row = &facts
            .statuses
            .iter()
            .find(|s| s.order.cloid.as_deref() == Some(&order.id))
            .unwrap()
            .order;
        let action = d
            .run
            .cancel(
                m,
                "0x2222222222222222222222222222222222222222",
                &order.id,
                row,
            )
            .unwrap();
        let p = d
            .run
            .reserve(order.id, action, now + 10 + i, now + 6000)
            .unwrap();
        d.run.outcome(&p, Outcome::Unknown).unwrap();
    }
    assert_eq!(d.run.backoff.len(), 2);
    assert_ne!(d.run.access(&b, now + 20, true), Access::Trading);
    d.run.audit(m, &facts).unwrap();
    d.run.confirm_open_cancels(&facts, now + 6000).unwrap();
    assert_eq!(d.run.backoff.len(), 2);
    d.run.confirm_open_cancels(&facts, now + 6001).unwrap();
    assert!(d.run.backoff.is_empty());
    assert_eq!(d.run.ledger.available(&snap.account).unwrap(), before);
    assert_eq!(d.run.withdrawals.len(), 4);
    assert_eq!(d.run.ledger.active().filter(|o| o.pending()).count(), 0);
}
#[test]
fn late_trade_updates_cost_but_not_an_expired_pair() {
    use grid_engine::ledger::{Fill, Token};
    let (_dir, mut d, _, _) = test_driver();
    let now = d.run.last_sync;
    let mut e = evidence(&d);
    let s = e
        .statuses
        .iter_mut()
        .find(|s| s.order.side == Side::Buy)
        .unwrap();
    s.order.remaining -= dec!(0.01);
    let px = s.order.price;
    e.fills = Ok(vec![Fill {
        oid: s.order.oid,
        tid: 811,
        side: Side::Buy,
        price: px,
        qty: dec!(0.01),
        time: now + 1,
        fee: dec!(0.000004),
        token: Token::HYPE,
    }]);
    d.run.last_rebuild = now + 2;
    d.run.audit(&e.market, &e).unwrap();
    assert_eq!(d.run.ledger.cash(), dec!(480) - px * dec!(0.01));
    assert_eq!(d.run.ledger.hype(), dec!(3.009996));
    assert!(d.run.ledger.obligations().is_empty());
}
#[test]
fn manual_review_requires_flat_orders_pause_and_exact_balances() {
    let (_dir, mut d, _, mut snap) = test_driver();
    let totals = (dec!(481), dec!(3));
    assert!(!d.run.accept_external(&snap, totals).unwrap());
    d.run.authority.pause();
    assert!(!d.run.accept_external(&snap, totals).unwrap());
    for o in d.run.ledger.active().cloned().collect::<Vec<_>>() {
        d.run
            .ledger
            .terminal(&o.id, o.oid.unwrap(), o.filled)
            .unwrap();
    }
    snap.account = d.run.ledger.simulated_account();
    assert!(!d.run.accept_external(&snap, totals).unwrap());
    snap.account.total_cash = totals.0;
    snap.account.free_cash = totals.0;
    assert!(d.run.accept_external(&snap, totals).unwrap());
    d.run.confirm(&snap, d.run.last_sync + 1).unwrap();
    assert_eq!(d.run.ledger.cash(), dec!(480));
    assert_eq!(d.run.authority.intent(), Intent::Paused);
}
#[test]
fn durable_monitor_history_reopens_without_a_listener() {
    let (dir, mut d, _, _) = test_driver();
    let n = if cfg!(debug_assertions) { 175 } else { 10_000 };
    for i in 0..n {
        if i == n / 2 {
            d.tick(crash(d.run.last_sync + 1)).unwrap();
        }
        d.save("audit").unwrap();
    }
    let path = dir.0.join("local.sqlite");
    drop(d);
    let start = Instant::now();
    let store = Store::open(&path, "offline").unwrap();
    let ms = start.elapsed().as_secs_f64() * 1000.;
    let last = store.latest().unwrap().unwrap();
    let row = |seq| {
        serde_json::from_slice::<serde_json::Value>(&store.snapshot(seq).unwrap().unwrap()).unwrap()
    };
    assert_eq!(last.seq, n + 1);
    let first = row(1);
    assert_eq!(
        first["archive"]["image"]["frame"]["orders"]
            .as_array()
            .unwrap()
            .len(),
        8
    );
    assert_eq!(first["archive"]["summary"]["halted"], false);
    assert_eq!(row(n / 2)["archive"]["anchor"], 1);
    assert_eq!(row(n + 1)["archive"]["anchor"], n / 2 + 1);
    assert_eq!(row(n / 2 + 1)["archive"]["summary"]["halted"], true);
    println!(
        "archive records={} bytes={} reopen_ms={ms:.3}",
        last.seq,
        fs::metadata(path).unwrap().len()
    );
}

#[test]
fn committed_risk_queue_latency() {
    let (_dir, mut d, _, _) = test_driver();
    let seed = serde_json::to_vec(&d.run).unwrap();
    let mut samples = Vec::new();
    let n = if cfg!(debug_assertions) { 8 } else { 512 };
    for i in 0..n {
        d.run = serde_json::from_slice(&seed).unwrap();
        d.archive = Default::default(); // Include a fresh chart image in every measured commit.
        let msg = crash(d.run.last_sync + i + 1);
        let start = Instant::now();
        d.tick(msg).unwrap();
        samples.push(start.elapsed().as_nanos());
        assert_eq!(d.run.withdrawals.len(), 4);
        assert_eq!(d.seq, i as u64 + 1);
    }
    let last = d.db.latest().unwrap().unwrap();
    assert_eq!(last.kind, "risk");
    let resumed: Session = serde_json::from_slice(&last.state).unwrap();
    assert_eq!(resumed.withdrawals, d.run.withdrawals);
    samples.sort_unstable();
    let len = samples.len();
    println!(
        "driver_tick_to_durable_queue_ns n={len} p50={} p99={} max={}",
        samples[len / 2],
        samples[(len * 99).div_ceil(100) - 1],
        samples[len - 1]
    );
}

#[tokio::test]
async fn account_hint_wakes_one_normal_cycle_without_mutating_the_ledger() {
    let (_dir, mut d, _, _) = test_driver();
    let (_market, ticks) = mpsc::channel(1);
    d.ticks = ticks;
    let (tx, rx) = mpsc::channel(1);
    d.changes = Some(rx);
    let before = d.run.ledger.clone();
    let mut cycles = 0;
    timeout(
        Duration::from_secs(2),
        d.operate(async |driver| {
            cycles += 1;
            if cycles == 1 {
                tx.try_send(()).unwrap();
                assert!(tx.try_send(()).is_err());
            } else {
                assert!(!driver.account_changed());
                driver.detaching = true;
            }
            Ok(Duration::from_secs(8))
        }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(cycles, 2);
    assert_eq!(before, d.run.ledger);
}

#[tokio::test]
async fn account_notification_does_not_override_backoff_or_disable_timer_fallback() {
    for offline in [false, true] {
        let (_dir, mut d, _, _) = test_driver();
        let (_market, ticks) = mpsc::channel(1);
        d.ticks = ticks;
        let (tx, rx) = mpsc::channel(1);
        d.changes = Some(rx);
        let mut sender = Some(tx);
        let mut cycles = 0;
        let started = Instant::now();
        timeout(
            Duration::from_secs(2),
            d.operate(async |driver| {
                cycles += 1;
                if cycles == 1 {
                    if offline {
                        sender.take();
                    } else {
                        sender.as_ref().unwrap().try_send(()).unwrap();
                    }
                } else {
                    assert!(started.elapsed() >= Duration::from_millis(75));
                    assert!(!driver.account_changed());
                    driver.detaching = true;
                }
                Ok(Duration::from_millis(80))
            }),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(cycles, 2);
    }
}

#[test]
fn restart_rebuilds_open_order_index_without_releasing_reservations() {
    let (_dir, mut d, _, snap) = test_driver();
    let ids = d
        .run
        .ledger
        .active()
        .map(|o| (o.id.clone(), o.oid.unwrap(), o.side))
        .collect::<Vec<_>>();
    let before = d.run.ledger.available(&snap.account).unwrap();
    d.save("audit").unwrap();
    let bytes = d.db.latest().unwrap().unwrap().state;
    let mut resumed: Session = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(resumed.ledger, d.run.ledger);
    resumed.recover_preparation().unwrap();
    assert_eq!(resumed.ledger.active().count(), ids.len());
    assert_eq!(resumed.ledger.available(&snap.account).unwrap(), before);
    for (id, oid, side) in ids {
        assert_eq!(resumed.ledger.order_by_oid(oid), d.run.ledger.order(&id));
        assert_eq!(resumed.withdrawals.contains(&id), side == Side::Buy);
    }
    assert!(resumed.queue.is_empty());
}

#[test]
fn unknown_receipt_survives_restart_empty_book_and_exhausted_probes() {
    let (_dir, mut d, binding, mut snap) = test_driver();
    let m = mainnet_fixture();
    let now = d.run.last_sync;
    for order in d.run.ledger.active().cloned().collect::<Vec<_>>() {
        d.run
            .ledger
            .terminal(&order.id, order.oid.unwrap(), order.filled)
            .unwrap();
    }
    snap.account = d.run.ledger.simulated_account();
    let empty = evidence(&d);
    let (id, action) = d
        .run
        .place(&m, &d.model, &snap, d.book.unwrap())
        .unwrap()
        .unwrap();
    let pending = d.run.reserve(id.clone(), action, now, now + 5000).unwrap();
    d.run.outcome(&pending, Outcome::Unknown).unwrap();
    d.save("receipt").unwrap();
    let mut resumed: Session =
        serde_json::from_slice(&d.db.latest().unwrap().unwrap().state).unwrap();
    resumed.recover_preparation().unwrap();
    let reserved = resumed.ledger.available(&snap.account).unwrap();
    assert!(reserved.locked_cash > dec!(0) || reserved.locked_hype > dec!(0));
    for attempt in 1..=7 {
        let at = now + attempt * 600_000;
        assert!(resumed.probe(at).unwrap());
        assert!(resumed.audit(&m, &empty).is_err());
        assert!(resumed.confirm(&snap, at).is_err());
        assert_eq!(resumed.ledger.order(&id).unwrap().phase, Phase::Unknown);
        assert_eq!(resumed.ledger.available(&snap.account).unwrap(), reserved);
        assert!(resumed.backoff.contains_key(&id));
        assert_ne!(resumed.access(&binding, at, true), Access::Trading);
    }
    assert_eq!(resumed.alarm.as_deref(), Some("unknown_order_exhausted"));
}

#[test]
fn absence_requires_expiry_two_matching_reads_and_new_audit_even_after_restart() {
    use super::recovery::{Observation, settle};
    let (_dir, mut d, binding, mut snap) = test_driver();
    let m = mainnet_fixture();
    let now = d.run.last_sync;
    for order in d.run.ledger.active().cloned().collect::<Vec<_>>() {
        d.run
            .ledger
            .terminal(&order.id, order.oid.unwrap(), order.filled)
            .unwrap();
    }
    snap.account = d.run.ledger.simulated_account();
    let (id, action) = d
        .run
        .place(&m, &d.model, &snap, d.book.unwrap())
        .unwrap()
        .unwrap();
    let p = d.run.reserve(id.clone(), action, now, now + 5000).unwrap();
    d.run.outcome(&p, Outcome::Unknown).unwrap();
    d.run.queue_risk(true);
    assert!(d.run.expired_placement(now + 35000).is_none());
    let order = d.run.expired_placement(now + 35001).unwrap().clone();
    let mut legacy = serde_json::to_value(&d.run).unwrap();
    for field in [
        "placement_expiry",
        "last_absence_ms",
        "placement_blocked_until",
    ] {
        legacy.as_object_mut().unwrap().remove(field);
    }
    let mut run: Session = serde_json::from_value(legacy).unwrap();
    run.recover_preparation().unwrap();
    assert!(run.expired_placement(now + 39000).is_none());
    assert_eq!(run.expired_placement(now + 39001), Some(&order));
    let sample = |ms| Observation {
        at: now + ms,
        account: snap.account.clone(),
    };
    let reserved = run.ledger.clone();
    assert!(!settle(&mut run, &order, sample(39000), sample(45000)).unwrap());
    assert!(!settle(&mut run, &order, sample(40000), sample(44999)).unwrap());
    let mut held = sample(45000);
    held.account.free_hype -= dec!(0.01);
    assert!(!settle(&mut run, &order, sample(40000), held).unwrap());
    let shifted = |ms| {
        let mut s = sample(ms);
        s.account.total_cash += dec!(1);
        s.account.free_cash += dec!(1);
        s
    };
    assert!(!settle(&mut run, &order, shifted(40000), shifted(45000)).unwrap());
    run.preparing = Some(vec![id.clone()]);
    assert!(!settle(&mut run, &order, sample(40000), sample(45000)).unwrap());
    run.preparing = None;
    assert_eq!(run.ledger, reserved);
    assert!(run.withdrawals.contains(&id));
    assert!(settle(&mut run, &order, sample(40000), sample(45000)).unwrap());
    assert!(!settle(&mut run, &order, sample(40000), sample(45000)).unwrap());
    assert!(run.backoff.is_empty() && run.withdrawals.is_empty() && run.queue.is_empty());
    assert_eq!(run.ledger.order(&id).unwrap().phase, Phase::Closed);
    assert_eq!(run.ledger.order(&id).unwrap().oid, None);
    assert_eq!(run.ledger.lots(), reserved.lots());
    assert_eq!(run.ledger.cash(), reserved.cash());
    assert_ne!(run.access(&binding, now + 45000, true), Access::Trading);
    d.run = run;
    d.save("expired_unobserved").unwrap();
    let mut run: Session = serde_json::from_slice(&d.db.latest().unwrap().unwrap().state).unwrap();
    run.recover_preparation().unwrap();
    run.confirm(&snap, now + 45001).unwrap();
    assert_eq!(run.access(&binding, now + 45002, true), Access::Trading);
    let (new_id, action) = run
        .place(&m, &d.model, &snap, d.book.unwrap())
        .unwrap()
        .unwrap();
    assert_ne!(new_id, id);
    let next = run
        .reserve(new_id.clone(), action, now + 45003, now + 50000)
        .unwrap();
    assert!(next.nonce > p.nonce);
    run.outcome(&next, Outcome::Unknown).unwrap();
    let second = run.ledger.order(&new_id).unwrap().clone();
    assert!(settle(&mut run, &second, sample(90000), sample(95000)).unwrap());
    assert!(run.placement_blocked_until > now + 95000);
}

#[test]
fn range_upgrade_is_bound_and_cannot_spend_old_orders_before_terminal_evidence() {
    let (_dir, mut d, old, mut snap) = test_driver();
    let t = d.run.last_sync;
    let m = mainnet_fixture();
    let before = (
        d.run.ledger.cash(),
        d.run.ledger.hype(),
        serde_json::to_vec(&d.run.nonce).unwrap(),
    );
    assert_eq!(d.run.activate_range(), Err(Risk::Protected));
    let b = Binding::new(
        Network::Mainnet,
        "0x2222222222222222222222222222222222222222",
        grid_engine::range::VERSION,
        b"offline",
        old.terms(),
    )
    .unwrap();
    assert_ne!(b, old);
    d.run.authority = Preview::new(b.clone(), t).unwrap().approve(&b, t).unwrap();
    assert_eq!(d.run.check_strategy(), Err(Risk::Protected));
    d.run.activate_range().unwrap();
    assert_eq!(d.run.withdrawals.len(), 8);
    assert!(d.run.queue.is_empty());
    assert_eq!(d.run.ledger.reserve(), rust_decimal::Decimal::ZERO);
    let book = d.book.unwrap();
    d.run.retarget(&m, &d.model, &snap, book).unwrap();
    assert!(d.run.queue.is_empty());
    assert!(d.run.place(&m, &d.model, &snap, book).is_err());
    let mut e = evidence(&d);
    for status in &mut e.statuses {
        status.state = OrderState::Canceled;
    }
    d.run.audit(&m, &e).unwrap();
    d.run.queue_risk(false);
    assert!(d.run.withdrawals.is_empty());
    assert_eq!(
        before,
        (
            d.run.ledger.cash(),
            d.run.ledger.hype(),
            serde_json::to_vec(&d.run.nonce).unwrap()
        )
    );
    snap.account = d.run.ledger.simulated_account();
    d.run.confirm(&snap, t + 2).unwrap();
    d.run.retarget(&m, &d.model, &snap, book).unwrap();
    assert!(!d.run.queue.is_empty());
    let (id, _) = d.run.place(&m, &d.model, &snap, book).unwrap().unwrap();
    assert!(d.run.ledger.order(&id).unwrap().qty <= dec!(0.20));
    assert!(!d.defer_range_read(t + 3));
    d.run.ledger.ack(&id, 900).unwrap();
    assert!(d.defer_range_read(t + 3));
    use grid_exchange::venue::VenueError;
    for error in [VenueError::Transport, VenueError::RateLimit] {
        d.clock_failed(error, Some(t + 3)).unwrap();
        assert_eq!(d.run.alarm.as_deref(), Some("clock_retry"));
        assert!(d.run.withdrawals.is_empty() && d.verified.is_none());
        assert_ne!(d.run.access(&b, t + 3, true), Access::Trading);
    }
    d.order_read_failed(t + 3).unwrap();
    assert!(d.run.withdrawals.is_empty());
    assert!(d.verified.is_none());
    d.inhibit("read_budget", false).unwrap();
    assert!(d.verified.is_none());
    assert!(d.run.withdrawals.is_empty());
    assert_ne!(d.run.access(&b, t + 3, true), Access::Trading);
    let mut fresh_book = book;
    fresh_book.at = t + 60002;
    d.book = Some(fresh_book);
    assert!(!d.defer_range_read(t + 60002));
    d.book = Some(book);
    d.tick(crash(t + 4)).unwrap();
    assert!(!d.run.ledger.halted());
    assert!(d.run.withdrawals.is_empty());
    let mut saved: Session = serde_json::from_slice(&serde_json::to_vec(&d.run).unwrap()).unwrap();
    saved.recover_preparation().unwrap();
    assert!(saved.withdrawals.is_empty());
    assert_eq!(saved.ledger.range(), d.run.ledger.range());
    assert_ne!(saved.access(&old, t + 5, true), Access::Trading);
    for (error, high) in [
        (VenueError::Clock, Some(t + 5)),
        (VenueError::Transport, None),
        (VenueError::Transport, Some(t + 61_000)),
    ] {
        d.clock_failed(error, high).unwrap();
        assert_eq!(d.run.alarm.as_deref(), Some("clock_unavailable"));
        assert_eq!(d.run.withdrawals.as_slice(), std::slice::from_ref(&id));
        d.run.withdrawals.clear();
    }
    d.order_read_failed(t + 61_000).unwrap();
    assert_eq!(d.run.withdrawals.len(), 1);
    d.control("pause").unwrap();
    assert_eq!(d.run.withdrawals, [id]);
}

#[tokio::test]
async fn carry_drains_old_orders_then_resumes_only_the_new_generation() {
    let (dir, mut d, old, mut snap) = test_driver();
    let now = d.run.last_sync;
    let m = mainnet_fixture();
    let book = d.book.unwrap();
    let binding = |v: &str| {
        Binding::new(
            Network::Mainnet,
            "0x2222222222222222222222222222222222222222",
            v,
            b"offline",
            old.terms(),
        )
        .unwrap()
    };
    let range = binding(grid_engine::range::VERSION);
    let carry = binding(grid_engine::carry::VERSION);
    assert_eq!(d.run.activate_carry(&carry, now), Err(Risk::Protected));
    d.run.authority = Preview::new(range.clone(), now)
        .unwrap()
        .approve(&range, now)
        .unwrap();
    d.run.activate_range().unwrap();
    let mut proof = evidence(&d);
    for s in &mut proof.statuses {
        s.state = OrderState::Canceled;
    }
    d.run.audit(&m, &proof).unwrap();
    d.run.queue_risk(false);
    snap.account = d.run.ledger.simulated_account();
    d.run.confirm(&snap, now + 1).unwrap();
    d.run.retarget(&m, &d.model, &snap, book).unwrap();
    let (id, _) = d.run.place(&m, &d.model, &snap, book).unwrap().unwrap();
    assert_eq!(d.run.activate_carry(&carry, now + 2), Err(Risk::Protected));
    d.run.ledger.ack(&id, 999).unwrap();
    d.run.activate_carry(&carry, now + 2).unwrap();
    d.run.check_strategy().unwrap();
    assert_eq!(d.run.withdrawals, [id]);
    assert!(d.run.ledger.carry_capital().is_none());
    assert!(d.run.place(&m, &d.model, &snap, book).is_err());
    let mut proof = evidence(&d);
    // The first V3 placement predates this audit by one millisecond.
    assert_eq!(d.run.audit(&m, &proof), Err(Risk::Uncertain));
    proof.start_ms = now;
    for s in &mut proof.statuses {
        s.state = OrderState::Canceled;
    }
    d.run.audit(&m, &proof).unwrap();
    d.run.queue_risk(false);
    snap.account = d.run.ledger.simulated_account();
    d.run.confirm(&snap, now + 3).unwrap();
    d.run.retarget(&m, &d.model, &snap, book).unwrap();
    assert!(d.run.ledger.carry_capital().is_some());
    let size = d.run.queue.len();
    assert!((1..=8).contains(&size));
    let mut next = 1000;
    while let Some((id, _)) = d.run.place(&m, &d.model, &snap, book).unwrap() {
        d.run.ledger.ack(&id, next).unwrap();
        next += 1;
        snap.account = d.run.ledger.simulated_account();
    }
    assert_eq!(d.run.ledger.active().count(), size);
    let mut resumed: Session =
        serde_json::from_slice(&serde_json::to_vec(&d.run).unwrap()).unwrap();
    resumed.recover_preparation().unwrap();
    assert!(!resumed.reset);
    assert!(resumed.queue.is_empty() && resumed.withdrawals.is_empty());
    assert_eq!(resumed.ledger.carry_capital(), d.run.ledger.carry_capital());
    resumed.confirm(&snap, now + 4).unwrap();
    resumed.retarget(&m, &d.model, &snap, book).unwrap();
    assert!(resumed.place(&m, &d.model, &snap, book).unwrap().is_none());
    assert!(resumed.activate_carry(&carry, now + 5).is_err());
    d.run = resumed;
    // Detach long enough for the previous account evidence to expire.
    let now = now + 60_000;
    d.synced = false;
    d.book = None;
    d.verified = None;
    let (tx, rx) = mpsc::channel(4);
    d.ticks = rx;
    tx.try_send(Tick::Offline).unwrap();
    tx.try_send(Tick::Sync(d.run.history.clone(), now + 6))
        .unwrap();
    tx.try_send(Tick::Book(Quote {
        bid: book.bid,
        ask: book.ask,
        time: now + 6,
    }))
    .unwrap();
    d.warm_carry(now + 6).await.unwrap();
    assert!(d.book.is_some());
    assert!(d.fresh(now + 7));
    assert!(d.verified.is_none() && d.run.withdrawals.is_empty());
    assert_eq!(d.run.ledger.active().count(), size);
    assert_ne!(d.run.access(&carry, now + 7, true), Access::Trading);
    d.run.confirm(&snap, now + 8).unwrap();
    assert_eq!(d.run.access(&carry, now + 8, true), Access::Trading);
    d.verified = Some(snap.account.clone());
    exercise_hot_switch(&mut d, &dir.0, &snap);
    exercise_continuous(&mut d, &dir.0, &snap);
}

fn exercise_continuous(d: &mut Driver, root: &Path, snap: &Snapshot) {
    use grid_engine::carry::Bids;
    let path = root.join("test.json");
    Config::request_policy(&path, &["flexible".into(), "4".into()]).unwrap();
    d.refresh_policy(&path, Access::Trading).unwrap();
    let prior: Session = serde_json::from_slice(&serde_json::to_vec(&d.run).unwrap()).unwrap();
    let old = d.seq;
    Config::request_policy(&path, &["continuous".into(), "4".into()]).unwrap();
    d.refresh_policy(&path, Access::Trading).unwrap();
    assert_eq!(d.seq, old + 1);
    let head = d.db.latest().unwrap().unwrap();
    let mut restored: Session = serde_json::from_slice(&head.state).unwrap();
    restored.recover_preparation().unwrap();
    assert_eq!(
        restored.ledger.carry_policy().unwrap().bids,
        Bids::Continuous
    );
    assert_eq!(restored.ledger.range(), d.run.ledger.range());
    assert_eq!(
        restored.ledger.carry_capital(),
        d.run.ledger.carry_capital()
    );
    assert_eq!(restored.ledger.carry_funded(), prior.ledger.carry_funded());
    assert_eq!(restored.ledger.cash(), prior.ledger.cash());
    assert_eq!(restored.ledger.hype(), prior.ledger.hype());
    assert_eq!(
        restored.ledger.active().collect::<Vec<_>>(),
        prior.ledger.active().collect::<Vec<_>>()
    );
    assert_eq!(restored.last_rebuild, restored.ledger.last_close());
    assert!(
        restored.ledger.carry_capital().unwrap().held
            >= (restored.ledger.hype() - restored.ledger.limits().base)
                / rust_decimal::Decimal::TWO
    );
    d.refresh_policy(&path, Access::Trading).unwrap();
    assert_eq!(d.seq, old + 1);
    let m = mainnet_fixture();
    d.run.retarget(&m, &d.model, snap, d.book.unwrap()).unwrap();
    assert!(d.run.withdrawals.is_empty() || d.run.queue.is_empty());
    assert!(
        d.run
            .ledger
            .active()
            .all(|o| prior.ledger.order(&o.id) == Some(o)
                || prior.ledger.order(&o.id).unwrap().oid == o.oid)
    );
    let mut revert = restored;
    assert!(
        revert
            .switch_policy(prior.ledger.carry_policy().unwrap(), Access::Trading)
            .unwrap()
    );
    assert!(!revert.ledger.continuous());
    revert.check_strategy().unwrap();
}

fn exercise_hot_switch(d: &mut Driver, root: &Path, snap: &Snapshot) {
    use grid_engine::carry::{Bids, Policy};
    let path = root.join("test.json");
    let sidecar = root.join("test.json.policy.json");
    let original = serde_json::to_value(&d.run).unwrap();
    let seq = d.seq;
    d.refresh_policy(&path, Access::Trading).unwrap();
    for malformed in [
        "{",
        r#"{"bids":"ladder","levels":5}"#,
        r#"{"bids":"ladder","levels":0}"#,
        r#"{"bids":"ladder","levels":2,"base":0}"#,
        r#"{"bids":"unknown","levels":4}"#,
        &" ".repeat(1025),
    ] {
        fs::write(&sidecar, malformed).unwrap();
        assert!(Config::policy(&path).is_err());
        d.refresh_policy(&path, Access::Trading).unwrap();
    }
    let policy = Policy {
        bids: Bids::Ladder,
        levels: 1,
    };
    let config = json!({
        "strategy":"carry-v3", "network":"testnet",
        "account":format!("0x{}", "1".repeat(40)),
        "agent":format!("0x{}", "2".repeat(40)),
        "python":root.join("unused-python"), "bridge":root.join("unused-bridge"),
        "lots":[], "limits":d.run.ledger.limits(), "terms":d.run.authority.binding().terms()
    });
    let bytes = serde_json::to_vec(&config).unwrap();
    fs::write(&path, &bytes).unwrap();
    Config::request_policy(&path, &["ladder".into(), "1".into()]).unwrap();
    assert!(Config::request_policy(&path, &["flexible".into(), "5".into()]).is_err());
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(Config::policy(&path).unwrap(), Some(policy));
    d.refresh_policy(&path, Access::CancelOnly(Block::Paused))
        .unwrap();
    assert_eq!(serde_json::to_value(&d.run).unwrap(), original);
    let id = d.run.ledger.active().next().unwrap().id.clone();
    d.run.withdrawals.push(id);
    d.refresh_policy(&path, Access::Trading).unwrap();
    d.run.withdrawals.clear();
    assert_eq!(d.seq, seq);
    d.refresh_policy(&path, Access::Trading).unwrap();
    let commit = d.db.latest().unwrap().unwrap();
    assert_eq!(commit.seq, seq + 1);
    let mut saved: Session = serde_json::from_slice(&commit.state).unwrap();
    saved.recover_preparation().unwrap();
    assert_eq!(saved.ledger.carry_policy(), Some(policy));
    assert!(saved.reset && saved.queue.is_empty());
    assert_eq!(saved.ledger.range(), d.run.ledger.range());
    let changed = serde_json::to_value(&saved).unwrap();
    for field in [
        "nonce",
        "history",
        "last_sync",
        "expected_cash",
        "expected_hype",
        "started",
    ] {
        assert_eq!(original[field], changed[field]);
    }
    for field in ["orders", "lots", "cash", "fills", "serial"] {
        assert_eq!(original["ledger"][field], changed["ledger"][field]);
    }
    assert_eq!(
        original["ledger"]["carry"]["funded"],
        changed["ledger"]["carry"]["funded"]
    );
    d.refresh_policy(&path, Access::Trading).unwrap();
    assert_eq!(d.seq, seq + 1);
    d.run
        .retarget(&mainnet_fixture(), &d.model, snap, d.book.unwrap())
        .unwrap();
    assert!(!d.run.withdrawals.is_empty());
    assert!(d.run.queue.is_empty());
    assert_eq!(d.run.ledger.active().count(), saved.ledger.active().count());
    // Before any withdrawal, explicitly reverting should restore the original
    // allocation without a second grant, new opening or model rebuild.
    d.run = saved;
    fs::write(&sidecar, serde_json::to_vec(&Policy::default()).unwrap()).unwrap();
    d.refresh_policy(&path, Access::Trading).unwrap();
    d.run
        .retarget(&mainnet_fixture(), &d.model, snap, d.book.unwrap())
        .unwrap();
    assert!(d.run.withdrawals.is_empty() && d.run.queue.is_empty());
    assert_eq!(d.run.ledger.carry_policy(), Some(Policy::default()));
}
