#![cfg(feature = "app")]
use hype_grid::{
    BAR_MS, WARMUP,
    authority::{Access, Binding, Preview, Terms},
    execution::{Action, Session},
    ledger::{Account, Ledger, Limits, Lot, Phase, Risk},
    market::{Network, mainnet_fixture},
    planner::Book,
    simulation::synthetic,
    store::Store,
    venue::{Fees, Outcome, Snapshot},
};
use rust_decimal::dec;
fn fixture() -> (Session, Binding, Snapshot, i64) {
    let t = synthetic(WARMUP as u64).close_ms();
    let terms = Terms {
        expires_ms: t + 20 * BAR_MS,
        cleanup_ms: 60_000,
        allow_restart: true,
    };
    let binding = Binding::new(
        Network::Mainnet,
        "0x2222222222222222222222222222222222222222",
        "H/2",
        b"offline-fixture",
        terms,
    )
    .unwrap();
    let grant = Preview::new(binding.clone(), t)
        .unwrap()
        .approve(&binding, t + 1)
        .unwrap();
    let ledger = Ledger::new(
        "offline-only".into(),
        Limits::simulation(),
        vec![Lot {
            source: "initial".into(),
            qty: dec!(2),
            cost: dec!(120),
            time: 1,
        }],
    )
    .unwrap();
    let account = Account {
        total_hype: dec!(3),
        free_hype: dec!(3),
        total_cash: dec!(480),
        free_cash: dec!(480),
        manual_cost: dec!(0),
        manual_buys: dec!(0),
        manual_sells: dec!(0),
        reported: vec![],
    };
    let snap = Snapshot {
        account,
        fees: Fees {
            maker: dec!(0.0004),
            taker: dec!(0.0007),
            referral_discount: dec!(0),
        },
        open: vec![],
    };
    (Session::new(grant, ledger, t + 1), binding, snap, t + 2)
}
#[test]
fn uncertain_network_boundary_survives_process_state_loss() {
    let (mut run, binding, snap, now) = fixture();
    let m = mainnet_fixture();
    let mut model = run.model(&m).unwrap();
    let bars = (0..=WARMUP as u64).map(synthetic).collect::<Vec<_>>();
    run.sync(&mut model, &bars, now).unwrap();
    run.confirm(&snap, now).unwrap();
    let book = Book {
        bid: bars.last().unwrap().close - dec!(0.001),
        ask: bars.last().unwrap().close + dec!(0.001),
        at: now,
    };
    assert_eq!(run.access(&binding, now, true), Access::Trading);
    let (id, action) = run.place(&m, &model, &snap, book).unwrap().unwrap();
    assert!(matches!(action, Action::Place(_)));
    let p = run.reserve(id.clone(), action, now, now + 5000).unwrap();
    // A legacy writer and the multi-order writer must exchange the same
    // checkpoint while a single order might already be on the wire.
    let wire = serde_json::to_value(&run).unwrap();
    assert_eq!(
        wire["placement_expiry"],
        serde_json::json!([id, p.deadline])
    );
    assert_eq!(p.id, id);
    let batch: hype_grid::execution::BatchSession = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(serde_json::to_value(batch).unwrap(), wire);
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
        "target/execution-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&root).unwrap();
    let path = root.join("session.sqlite");
    let mut db = Store::open(&path, "test").unwrap();
    db.commit(0, now, "intent", &serde_json::to_vec(&run).unwrap(), b"{}")
        .unwrap();
    drop(db);
    let db = Store::open(&path, "test").unwrap();
    let mut resumed: Session =
        serde_json::from_slice(&db.latest().unwrap().unwrap().state).unwrap();
    assert_eq!(resumed.model(&m).unwrap(), model);
    resumed.outcome(&p, Outcome::Unknown).unwrap();
    assert_eq!(resumed.ledger.order(&id).unwrap().phase, Phase::Unknown);
    assert!(resumed.ledger.dispatch(&id).is_err());
    assert_eq!(resumed.confirm(&snap, now + 1), Err(Risk::Uncertain));
    assert!(!resumed.probe(now + 9999).unwrap());
    assert!(resumed.probe(now + 10000).unwrap());
    assert_ne!(resumed.access(&binding, now + 10001, true), Access::Trading);
    assert_eq!(
        run.ledger.available(&snap.account),
        resumed.ledger.available(&snap.account)
    );
    drop(db);
    std::fs::remove_dir_all(root).unwrap();
}
#[test]
fn unexpected_account_or_price_history_change_revokes_readiness() {
    let (mut run, binding, mut snap, now) = fixture();
    let m = mainnet_fixture();
    let mut model = run.model(&m).unwrap();
    let mut bars = (0..=WARMUP as u64).map(synthetic).collect::<Vec<_>>();
    run.sync(&mut model, &bars, now).unwrap();
    run.confirm(&snap, now).unwrap();
    snap.account.total_cash += dec!(1);
    assert_eq!(run.confirm(&snap, now + 1), Err(Risk::Facts));
    assert_ne!(run.access(&binding, now + 1, true), Access::Trading);
    bars[0].volume += dec!(1);
    assert_eq!(run.sync(&mut model, &bars, now), Err(Risk::Conflict));
    assert_eq!(run.sync(&mut model, &bars, now + BAR_MS), Err(Risk::Stale));
}

#[test]
fn single_writer_cannot_create_untrackable_batch_members() {
    let (mut run, _, snap, now) = fixture();
    let m = mainnet_fixture();
    let mut model = run.model(&m).unwrap();
    let bars = (0..=WARMUP as u64).map(synthetic).collect::<Vec<_>>();
    run.sync(&mut model, &bars, now).unwrap();
    run.confirm(&snap, now).unwrap();
    let mid = bars.last().unwrap().close;
    let book = Book {
        bid: mid - dec!(0.001),
        ask: mid + dec!(0.001),
        at: now,
    };
    let (ids, action) = run
        .place_batch(&m, &model, &snap, book, 8)
        .unwrap()
        .unwrap();
    assert_eq!(ids.len(), 1);
    assert_eq!(run.ledger.active().count(), 1);
    let pending = run.reserve_batch(ids, action, now, now + 5000).unwrap();
    assert_eq!(run.placement_expiry.as_ref().unwrap().0, pending.ids[0]);
    let mut wire = serde_json::to_value(&run).unwrap();
    wire["placement_expiry"] = serde_json::json!([[pending.ids[0], "another"], pending.deadline]);
    assert!(serde_json::from_value::<Session>(wire.clone()).is_err());
    wire["placement_expiry"] =
        serde_json::json!([[pending.ids[0], pending.ids[0]], pending.deadline]);
    assert!(serde_json::from_value::<hype_grid::execution::BatchSession>(wire).is_err());
}
