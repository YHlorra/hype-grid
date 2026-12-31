//! Offline transport stand-in. Timings include local planning and SQLite commits only.
use super::*;
use grid_engine::{evidence::OpenOrder, execution::BatchPending as Pending, ledger::Order};
use rust_decimal::Decimal;

fn observed(o: &Order) -> OpenOrder {
    OpenOrder {
        oid: o.oid.unwrap(),
        cloid: Some(o.id.clone()),
        side: o.side,
        price: o.price,
        qty: o.qty,
        remaining: o.remaining(),
        time: o.created,
    }
}

fn commit_request(d: &mut Driver, p: &Pending, outcomes: &[Outcome]) {
    let start = d.seq;
    d.run.preparing = Some(p.ids.clone());
    d.save("preparing").unwrap();
    let prepared: Session = serde_json::from_slice(&d.db.latest().unwrap().unwrap().state).unwrap();
    assert_eq!(prepared.preparing, Some(p.ids.clone()));
    d.run.preparing = None;
    d.save("intent").unwrap();
    let intent: Session = serde_json::from_slice(&d.db.latest().unwrap().unwrap().state).unwrap();
    assert!(intent.preparing.is_none());
    assert!(
        p.ids
            .iter()
            .all(|id| intent.ledger.order(id).unwrap().pending())
    );
    d.run.outcomes(p, outcomes).unwrap();
    d.save("receipt").unwrap();
    assert_eq!(d.seq, start + 3);
    let receipt: Session = serde_json::from_slice(&d.db.latest().unwrap().unwrap().state).unwrap();
    assert!(receipt.preparing.is_none());
}

struct Run {
    d: Driver,
    _dir: Fixture,
    requests: usize,
    commits: u64,
    local: Duration,
}

fn rotate(batch: bool) -> Run {
    let (dir, mut d, binding, mut snap) = rotation_fixture();
    let market = mainnet_fixture();
    let now = d.run.last_sync;
    let mut requests = 0;
    let started = Instant::now();
    let start_seq = d.seq;
    assert_eq!(d.run.access(&binding, now + 1, true), Access::Trading);
    let rows = snap.open.clone();
    for chunk in rows.chunks(if batch { 5 } else { 1 }) {
        let (ids, action) = if batch {
            d.run
                .cancel_batch(&market, "0x2222222222222222222222222222222222222222", chunk)
                .unwrap()
        } else {
            let id = chunk[0].cloid.clone().unwrap();
            let action = d
                .run
                .cancel(
                    &market,
                    "0x2222222222222222222222222222222222222222",
                    &id,
                    &chunk[0],
                )
                .unwrap();
            (vec![id], action)
        };
        let p = d
            .run
            .reserve_batch(ids, action, now + requests as i64 + 1, now + 8000)
            .unwrap();
        commit_request(&mut d, &p, &vec![Outcome::Canceled; p.ids.len()]);
        // A cancellation receipt does not release reservations. Independent
        // terminal order evidence closes the owned orders before any new bid.
        assert!(
            p.ids
                .iter()
                .all(|id| d.run.ledger.order(id).unwrap().pending())
        );
        requests += 1;
    }
    let mut proof = evidence(&d);
    proof.start_ms = d.run.started;
    for status in &mut proof.statuses {
        status.state = OrderState::Canceled;
    }
    let checked = grid_engine::execution::CheckedAudit::new(
        d.run.ledger.clone(),
        &market,
        &proof,
        d.run.cancel_deadlines.clone(),
        now + 100,
    )
    .unwrap();
    d.run.apply_audit(checked).unwrap();
    d.run.queue_risk(false);
    assert_eq!(d.run.ledger.active().count(), 0);
    snap.account = d.run.ledger.simulated_account();
    snap.open.clear();
    d.run.confirm(&snap, now + 100).unwrap();
    assert_eq!(d.run.access(&binding, now + 100, true), Access::Trading);
    d.run
        .retarget(&market, &d.model, &snap, d.book.unwrap())
        .unwrap();
    assert_eq!(d.run.queue.len(), 7);
    assert_eq!(
        d.run.queue.iter().filter(|q| q.side == Side::Buy).count(),
        4
    );
    assert_eq!(
        d.run.queue.iter().filter(|q| q.side == Side::Sell).count(),
        3
    );
    let mut placed = 0;
    while !d.run.queue.is_empty() {
        let (ids, action) = if batch {
            d.run
                .place_batch(&market, &d.model, &snap, d.book.unwrap(), 7)
                .unwrap()
                .unwrap()
        } else {
            let (id, action) = d
                .run
                .place(&market, &d.model, &snap, d.book.unwrap())
                .unwrap()
                .unwrap();
            (vec![id], action)
        };
        let results: Vec<_> = (0..ids.len())
            .map(|i| Outcome::Resting(1000 + (placed + i) as u64))
            .collect();
        let p = d
            .run
            .reserve_batch(ids, action, now + 200 + requests as i64, now + 8000)
            .unwrap();
        commit_request(&mut d, &p, &results);
        placed += p.ids.len();
        requests += 1;
        snap.account = d.run.ledger.simulated_account();
        snap.open = d.run.ledger.active().map(observed).collect();
        let mut proof = evidence(&d);
        proof.start_ms = d.run.started;
        let checked = grid_engine::execution::CheckedAudit::new(
            d.run.ledger.clone(),
            &market,
            &proof,
            d.run.cancel_deadlines.clone(),
            now + 250 + placed as i64,
        )
        .unwrap();
        d.run.apply_audit(checked).unwrap();
        d.run.confirm(&snap, now + 250 + placed as i64).unwrap();
    }
    assert_eq!(d.run.ledger.carry_funded(), dec!(15));
    assert_eq!(d.run.ledger.available(&snap.account).unwrap().gap, dec!(0));
    assert_eq!(placed, 7);
    assert_eq!(d.run.ledger.active().count(), 7);
    assert_eq!(
        d.run
            .ledger
            .active()
            .map(|o| &o.id)
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        7
    );
    assert_eq!(d.seq - start_seq, (requests * 3) as u64);
    Run {
        local: started.elapsed(),
        commits: d.seq - start_seq,
        d,
        _dir: dir,
        requests,
    }
}

#[test]
fn five_cancels_seven_orders_have_identical_ledger_with_two_batch_requests() {
    let a = rotate(false);
    let b = rotate(true);
    assert_eq!((a.requests, a.commits), (12, 36));
    assert_eq!((b.requests, b.commits), (2, 6));
    let orders = |d: &Driver| {
        let mut rows: Vec<_> = d
            .run
            .ledger
            .active()
            .map(|o| (o.id.clone(), o.oid, o.side as u8, o.price, o.qty, o.filled))
            .collect();
        rows.sort();
        rows
    };
    assert_eq!(orders(&a.d), orders(&b.d));
    assert_eq!(a.d.run.ledger.cash(), b.d.run.ledger.cash());
    assert_eq!(a.d.run.ledger.hype(), b.d.run.ledger.hype());
    assert_eq!(a.d.run.ledger.lots(), b.d.run.ledger.lots());
    assert_eq!(a.d.run.expected_cash, b.d.run.expected_cash);
    assert_eq!(a.d.run.expected_hype, b.d.run.expected_hype);
    assert_eq!(
        a.d.run
            .ledger
            .available(&a.d.run.ledger.simulated_account())
            .unwrap(),
        b.d.run
            .ledger
            .available(&b.d.run.ledger.simulated_account())
            .unwrap()
    );
    assert!(a.d.run.ledger.cash() > Decimal::ZERO);
    eprintln!(
        "local planning+SQLite only: single {:?}, batch {:?}; requests 12->2; preparation/intent/receipt commits 36->6; no network or signature timing included",
        a.local, b.local
    );
}

/// A fully local, already-adopted Carry account. Only the documented opening
/// inventory and funded reserve are seeded; all orders come from the planner.
pub(super) fn rotation_fixture() -> (Fixture, Driver, Binding, Snapshot) {
    use grid_engine::{
        carry::{Bids, Policy},
        ledger::{Ledger, Limits, Lot},
        signal::Model,
    };
    let (dir, mut d, old, mut snap) = test_driver();
    let market = mainnet_fixture();
    let mut model = Model::new("@107");
    for i in 0..=WARMUP {
        let mut b = synthetic(i as u64);
        b.open = dec!(68);
        b.close = if i == WARMUP { dec!(69.174) } else { dec!(68) };
        b.high = dec!(71);
        b.low = dec!(63);
        model.push(b.clone(), b.close_ms()).unwrap();
    }
    let now = model.signal().unwrap().close_ms;
    let make = |version| {
        Binding::new(
            Network::Mainnet,
            "0x2222222222222222222222222222222222222222",
            version,
            b"offline",
            old.terms(),
        )
        .unwrap()
    };
    let range = make(grid_engine::range::VERSION);
    let carry = make(grid_engine::carry::VERSION);
    let limits = Limits {
        cash: dec!(80),
        reserve: dec!(15),
        base: dec!(1),
        maximum: dec!(20),
        lower: dec!(50),
        upper: dec!(100),
        fee: dec!(0.0004),
        profit: dec!(0.01),
    };
    let ledger = Ledger::new_live(
        "offline-continuous-rotation".into(),
        limits,
        vec![Lot {
            source: "offline-opening".into(),
            time: 1,
            qty: dec!(0.92),
            cost: dec!(62.56),
        }],
    )
    .unwrap();
    let mut saved = serde_json::to_value(&ledger).unwrap();
    saved["last_close"] = json!(now);
    let ledger = serde_json::from_value(saved).unwrap();
    let auth = Preview::new(range.clone(), now)
        .unwrap()
        .approve(&range, now)
        .unwrap();
    d.run = Session::new(auth, ledger, now);
    d.model = model;
    d.run.history = d.model.history().iter().cloned().collect();
    d.run.checkpoint = String::from_utf8(d.model.checkpoint().unwrap()).unwrap();
    snap.account = d.run.ledger.simulated_account();
    snap.open.clear();
    d.run.confirm(&snap, now).unwrap();
    d.run.activate_range().unwrap();
    d.run.activate_carry(&carry, now).unwrap();
    // Independent adoption fixture. This reserve was funded before the
    // historical session, so it cannot be inferred from a fabricated sell.
    let mut saved = serde_json::to_value(&d.run).unwrap();
    saved["ledger"]["carry"]["funded"] = json!("15");
    d.run = serde_json::from_value(saved).unwrap();
    d.run.confirm(&snap, now + 1).unwrap();
    let mark = d.model.signal().unwrap().close;
    d.book = Some(Book {
        bid: mark - dec!(0.001),
        ask: mark + dec!(0.001),
        at: now,
    });
    d.run
        .retarget(&market, &d.model, &snap, d.book.unwrap())
        .unwrap();
    // The already-adopted account keeps its original small-account capital
    // anchor even after earlier sales increased cash. This fixes only that
    // historical reference, without changing balances or introducing orders.
    let mut saved = serde_json::to_value(&d.run).unwrap();
    saved["ledger"]["carry"]["capital"]["parked"] = json!("30");
    saved["ledger"]["carry"]["policy"] = json!({"bids":"flexible","levels":4});
    saved["reset"] = json!(true);
    saved["queue"] = json!([]);
    d.run = serde_json::from_value(saved).unwrap();
    d.run.confirm(&snap, now + 2).unwrap();
    d.run
        .retarget(&market, &d.model, &snap, d.book.unwrap())
        .unwrap();
    assert!(d.run.queue.len() >= 5);
    for oid in 101..106 {
        let (id, _) = d
            .run
            .place(&market, &d.model, &snap, d.book.unwrap())
            .unwrap()
            .unwrap();
        d.run.ledger.ack(&id, oid).unwrap();
        snap.account = d.run.ledger.simulated_account();
    }
    // The old session was observed between placement cycles with five
    // acknowledged orders. Its unsent remainder has no exchange occupancy.
    d.run.queue.clear();
    d.run.confirm(&snap, now + 3).unwrap();
    assert_eq!(d.run.access(&carry, now + 3, true), Access::Trading);
    assert!(
        d.run
            .switch_policy(
                Policy {
                    bids: Bids::Continuous,
                    levels: 4
                },
                Access::Trading
            )
            .unwrap()
    );
    snap.open = d.run.ledger.active().map(observed).collect();
    d.run
        .retarget(&market, &d.model, &snap, d.book.unwrap())
        .unwrap();
    assert_eq!(d.run.withdrawals.len(), 5);
    assert!(d.run.queue.is_empty());
    (dir, d, carry, snap)
}
