use super::*;
use grid_engine::{
    evidence::{OpenOrder, OrderStatus},
    execution::{BatchPending as Pending, CheckedAudit},
    ledger::{Fill, Token},
    reconcile::Evidence,
};

const ACCOUNT: &str = "0x2222222222222222222222222222222222222222";

fn restart(d: &mut Driver, stage: &str) -> Session {
    d.save(stage).unwrap();
    let mut run: Session = serde_json::from_slice(&d.db.latest().unwrap().unwrap().state).unwrap();
    run.recover_preparation().unwrap();
    run
}

fn placement(n: u64) -> (Fixture, Driver, Binding, Snapshot, Pending) {
    let (dir, mut d, b, mut snap) = batch::rotation_fixture();
    let m = mainnet_fixture();
    let now = d.run.last_sync;
    let mut proof = evidence(&d);
    proof.start_ms = d.run.started;
    for status in &mut proof.statuses {
        status.state = OrderState::Canceled;
    }
    d.run.audit(&m, &proof).unwrap();
    d.run.queue_risk(false);
    snap.account = d.run.ledger.simulated_account();
    snap.open.clear();
    d.run.confirm(&snap, now + 1).unwrap();
    d.run
        .retarget(&m, &d.model, &snap, d.book.unwrap())
        .unwrap();
    let (ids, action) = d
        .run
        .place_batch(&m, &d.model, &snap, d.book.unwrap(), n)
        .unwrap()
        .unwrap();
    assert_eq!(ids.len(), n as usize);
    let p = d
        .run
        .reserve_batch(ids, action, now + 2, now + 8000)
        .unwrap();
    (dir, d, b, snap, p)
}

fn open(d: &Driver, id: &str, oid: u64) -> OrderStatus {
    let o = d.run.ledger.order(id).unwrap();
    OrderStatus {
        order: OpenOrder {
            oid,
            cloid: Some(id.to_owned()),
            side: o.side,
            price: o.price,
            qty: o.qty,
            remaining: o.remaining(),
            time: o.created,
        },
        state: OrderState::Open,
        time: d.run.last_sync + 5,
    }
}

#[test]
fn restart_before_transport_releases_the_batch_only_after_a_durable_prepare() {
    let (_dir, mut d, _, snap, p) = placement(7);
    d.run.preparing = Some(p.ids.clone());
    let restored = restart(&mut d, "preparing");
    assert!(restored.ledger.active().next().is_none());
    assert!(restored.backoff.is_empty() && restored.placement_expiry.is_none());
    assert_eq!(restored.ledger.hype(), snap.account.total_hype);
    assert_eq!(restored.ledger.cash(), snap.account.total_cash);
    assert!(
        p.ids
            .iter()
            .all(|id| restored.ledger.order(id).unwrap().phase == Phase::Closed)
    );
}

#[test]
fn lost_receipt_after_intent_recovers_by_id_without_resending_or_double_charging() {
    let (_dir, mut d, b, mut snap, p) = placement(7);
    let held = d.run.ledger.available(&snap.account).unwrap();
    d.run = restart(&mut d, "intent");
    let t = d.run.last_sync;
    assert_eq!(d.run.ledger.available(&snap.account).unwrap(), held);
    assert_ne!(d.run.access(&b, t + 5, true), Access::Trading);
    assert_eq!(d.run.expired_placements(t + 40_000).len(), 7);
    let mut statuses: Vec<_> = p
        .ids
        .iter()
        .enumerate()
        .map(|(i, id)| open(&d, id, 2000 + i as u64))
        .collect();
    statuses.reverse();
    let partial = &mut statuses[0];
    partial.order.remaining -= dec!(0.04);
    let fill = Fill {
        oid: partial.order.oid,
        tid: 3000,
        price: partial.order.price,
        qty: dec!(0.04),
        side: partial.order.side,
        time: t + 6,
        fee: dec!(0.00001),
        token: Token::USDC,
    };
    let m = mainnet_fixture();
    let proof = Evidence {
        market: m.clone(),
        start_ms: d.run.started,
        end_ms: t + 10,
        statuses,
        fills: Ok(vec![fill]),
    };
    let checked =
        CheckedAudit::new(d.run.ledger.clone(), &m, &proof, Default::default(), t + 9).unwrap();
    d.run.apply_audit(checked).unwrap();
    assert!(d.run.backoff.is_empty() && d.run.placement_expiry.is_none());
    assert_eq!(d.run.ledger.active().count(), 7);
    assert_eq!(d.run.ledger.order(&p.ids[6]).unwrap().filled, dec!(0.04));
    let settled = d.run.ledger.clone();
    d.run.audit(&m, &proof).unwrap();
    assert_eq!(d.run.ledger, settled);
    snap.account = d.run.ledger.simulated_account();
    d.run.confirm(&snap, t + 12).unwrap();
    assert_eq!(d.run.access(&b, t + 12, true), Access::Trading);
    assert_eq!(d.run.ledger.order_by_oid(2006).unwrap().id, p.ids[6]);
}

#[test]
fn mixed_rejection_and_unknown_keep_successes_and_unresolved_reservations() {
    let (_dir, mut d, b, snap, p) = placement(4);
    let t = d.run.last_sync;
    d.run
        .outcomes(
            &p,
            &[
                Outcome::Resting(2101),
                Outcome::Rejected,
                Outcome::Unknown,
                Outcome::Unknown,
            ],
        )
        .unwrap();
    d.run = restart(&mut d, "receipt");
    let phase = |i: usize| d.run.ledger.order(&p.ids[i]).unwrap().phase;
    assert_eq!(
        [phase(0), phase(1), phase(2), phase(3)],
        [Phase::Open, Phase::Closed, Phase::Unknown, Phase::Unknown]
    );
    assert_eq!(d.run.backoff.len(), 2);
    assert!(d.run.confirm(&snap, t + 10).is_err());
    let m = mainnet_fixture();
    let proof = Evidence {
        market: m.clone(),
        start_ms: d.run.started,
        end_ms: t + 100,
        statuses: vec![open(&d, &p.ids[0], 2101), open(&d, &p.ids[2], 2103)],
        fills: Ok(vec![]),
    };
    let before = d.run.ledger.clone();
    assert!(d.run.audit(&m, &proof).is_err());
    assert_eq!(d.run.ledger, before);
    assert!(
        d.run
            .audit_partial(&m, &proof, &[p.ids[2].clone()])
            .is_err()
    );
    d.run.audit_partial(&m, &proof, &p.ids[3..]).unwrap();
    assert_eq!(d.run.ledger.order(&p.ids[2]).unwrap().oid, Some(2103));
    assert_eq!(d.run.expired_placements(t + 40_000).len(), 1);
    assert_eq!(d.run.ledger.order(&p.ids[3]).unwrap().phase, Phase::Unknown);
    assert_ne!(d.run.access(&b, t + 40, true), Access::Trading);
    assert_eq!(d.run.ledger.active().count(), 3);
}

#[test]
fn partial_fill_during_cancel_changes_cash_and_only_unfinished_members_remain() {
    let (_dir, mut d, _, snap) = batch::rotation_fixture();
    let t = d.run.last_sync;
    let m = mainnet_fixture();
    let (ids, action) = d.run.cancel_batch(&m, ACCOUNT, &snap.open).unwrap();
    let p = d.run.reserve_batch(ids, action, t + 2, t + 5000).unwrap();
    let mut results = [Outcome::Canceled; 5];
    results[4] = Outcome::Unknown;
    d.run.outcomes(&p, &results).unwrap();
    assert_eq!(d.run.ledger.active().count(), 5);
    let cash = d.run.ledger.cash();
    d.run = restart(&mut d, "receipt");
    let mut proof = evidence(&d);
    proof.start_ms = d.run.started;
    for status in &mut proof.statuses {
        status.time = t + 9;
        if status.order.cloid.as_ref() != Some(&p.ids[4]) {
            status.state = OrderState::Canceled;
        }
    }
    let row = proof
        .statuses
        .iter_mut()
        .find(|r| r.order.cloid.as_ref() == Some(&p.ids[0]))
        .unwrap();
    row.order.remaining -= dec!(0.02);
    let price = row.order.price;
    let side = row.order.side;
    proof.fills = Ok(vec![Fill {
        oid: row.order.oid,
        tid: 22222,
        time: t + 6,
        side,
        price,
        qty: dec!(0.02),
        fee: dec!(0.00001),
        token: Token::USDC,
    }]);
    let checked = CheckedAudit::new(
        d.run.ledger.clone(),
        &m,
        &proof,
        d.run.cancel_deadlines.clone(),
        t + 5010,
    )
    .unwrap();
    d.run.apply_audit(checked).unwrap();
    d.run.queue_risk(false);
    assert_eq!(d.run.withdrawals, p.ids[4..]);
    assert_eq!(d.run.ledger.active().count(), 1);
    assert_eq!(d.run.ledger.order(&p.ids[4]).unwrap().phase, Phase::Open);
    assert_eq!(d.run.ledger.order(&p.ids[0]).unwrap().filled, dec!(0.02));
    assert_eq!(
        d.run.ledger.cash(),
        cash + if side == Side::Buy { -price } else { price } * dec!(0.02) - dec!(0.00001)
    );
}

#[test]
fn bad_last_cancel_and_stale_reconciliation_cannot_mutate_the_live_ledger() {
    let (_dir, mut d, _, mut snap) = batch::rotation_fixture();
    let m = mainnet_fixture();
    let before = d.run.ledger.clone();
    let last = snap.open.last_mut().unwrap();
    last.oid += 9000;
    assert!(d.run.cancel_batch(&m, ACCOUNT, &snap.open).is_err());
    assert_eq!(before, d.run.ledger);
    let mut proof = evidence(&d);
    proof.start_ms = d.run.started;
    let checked =
        CheckedAudit::new(before, &m, &proof, Default::default(), d.run.last_sync).unwrap();
    d.run.cancel_batch(&m, ACCOUNT, &snap.open[..1]).unwrap();
    let actual = d.run.ledger.clone();
    assert_eq!(d.run.apply_audit(checked), Err(Risk::Stale));
    assert_eq!(actual, d.run.ledger);
}

#[test]
fn batch_limit_and_last_item_final_check_are_enforced() {
    let (_dir, mut d, b, snap, p) = placement(3);
    assert!(!d.run.queue.is_empty());
    let now = d.run.last_sync + 4;
    assert!(d.final_check(&b, &p, now, d.revision, Some(&snap.account)));
    let mut tampered = snap.account.clone();
    let last = d.run.ledger.order(p.ids.last().unwrap()).unwrap();
    match last.side {
        Side::Sell => tampered.free_hype = dec!(0),
        Side::Buy => tampered.free_cash = dec!(0),
    }
    assert!(!d.final_check(&b, &p, now, d.revision, Some(&tampered)));
    d.run.outcomes(&p, &[Outcome::Resting(11)]).unwrap();
    assert_eq!(d.run.backoff.len(), 3);
    assert!(
        p.ids
            .iter()
            .all(|id| d.run.ledger.order(id).unwrap().phase == Phase::Unknown)
    );
}

#[test]
fn one_open_one_filled_one_absent_keeps_the_proved_order_and_only_releases_the_missing_one() {
    use crate::recovery::{Observation, settle};
    let (_dir, mut d, _, _, p) = placement(3);
    let t = d.run.last_sync;
    d.run.outcomes(&p, &[Outcome::Unknown; 3]).unwrap();
    d.run = restart(&mut d, "intent");
    let open_order = open(&d, &p.ids[0], 3120);
    let mut filled = open(&d, &p.ids[1], 3121);
    filled.state = OrderState::Filled;
    filled.order.remaining = dec!(0);
    let trade = Fill {
        oid: 3121,
        tid: 51,
        side: filled.order.side,
        qty: filled.order.qty,
        price: filled.order.price,
        time: t + 4,
        fee: dec!(0.0001),
        token: Token::USDC,
    };
    let proof = Evidence {
        market: mainnet_fixture(),
        start_ms: d.run.started,
        end_ms: t + 100,
        statuses: vec![filled, open_order],
        fills: Ok(vec![trade]),
    };
    d.run
        .audit_partial(&proof.market, &proof, &p.ids[2..])
        .unwrap();
    d.run.queue_risk(false);
    assert!(d.run.withdrawals.is_empty());
    let settled = d.run.ledger.clone();
    d.run
        .audit_partial(&proof.market, &proof, &p.ids[2..])
        .unwrap();
    assert_eq!(d.run.ledger, settled);
    let absent = d.run.ledger.order(&p.ids[2]).unwrap().clone();
    let account = d.run.ledger.simulated_account();
    let sample = |ms| Observation {
        account: account.clone(),
        at: t + ms,
    };
    let mut unexplained = sample(45_000);
    unexplained.account.free_cash -= dec!(0.01);
    assert!(!settle(&mut d.run, &absent, sample(40_000), unexplained).unwrap());
    assert_eq!(d.run.ledger, settled);
    assert!(settle(&mut d.run, &absent, sample(40_000), sample(45_000)).unwrap());
    assert_eq!(d.run.ledger.active().count(), 1);
    assert_eq!(d.run.ledger.order_by_oid(3120).unwrap().phase, Phase::Open);
    assert_eq!(
        d.run.ledger.order_by_oid(3121).unwrap().phase,
        Phase::Closed
    );
    assert_eq!(d.run.ledger.order(&p.ids[2]).unwrap().phase, Phase::Closed);
    assert_eq!(d.run.expected_cash, d.run.ledger.cash());
    assert_eq!(d.run.expected_hype, d.run.ledger.hype());
    assert_eq!(d.run.ledger.carry_funded(), settled.carry_funded());
    assert_eq!(d.run.ledger.fills_from(t).count(), 1);
}

#[test]
fn previous_single_order_checkpoint_recovers_with_same_deadline() {
    let (_dir, d, _, _, p) = placement(1);
    let mut data = serde_json::to_value(&d.run).unwrap();
    assert_eq!(data["placement_expiry"], json!([p.ids[0], p.deadline]));
    // The first batch release also emitted one-element arrays.
    let mut interim = data.clone();
    interim["placement_expiry"] = json!([[p.ids[0]], p.deadline]);
    interim["preparing"] = json!([p.ids[0]]);
    let decoded: Session = serde_json::from_value(interim).unwrap();
    assert_eq!(decoded.preparing, Some(p.ids.clone()));
    assert_eq!(decoded.placement_expiry, Some((p.ids.clone(), p.deadline)));
    let mut old: Session = serde_json::from_value(data.clone()).unwrap();
    old.recover_preparation().unwrap();
    assert!(old.expired_placement(p.deadline + 30000).is_none());
    assert_eq!(
        old.expired_placement(p.deadline + 30001).unwrap().id,
        p.ids[0]
    );
    data["preparing"] = json!(p.ids[0]);
    let mut not_sent: Session = serde_json::from_value(data).unwrap();
    not_sent.recover_preparation().unwrap();
    assert_eq!(
        not_sent.ledger.order(&p.ids[0]).unwrap().phase,
        Phase::Closed
    );
    assert!(not_sent.backoff.is_empty() && not_sent.placement_expiry.is_none());
}

#[test]
fn one_post_only_rejection_replans_only_the_missing_level() {
    let (_dir, mut d, _, mut snap, p) = placement(7);
    let m = mainnet_fixture();
    let t = d.run.last_sync;
    let mut results: Vec<_> = (0..7).map(|i| Outcome::Resting(4400 + i)).collect();
    results[3] = Outcome::Rejected;
    d.run.outcomes(&p, &results).unwrap();
    assert!(d.run.reset && d.run.backoff.is_empty());
    let mut proof = evidence(&d);
    proof.start_ms = d.run.started;
    snap.open = proof.statuses.iter().map(|s| s.order.clone()).collect();
    d.run.audit(&m, &proof).unwrap();
    d.run.queue_risk(false);
    snap.account = d.run.ledger.simulated_account();
    d.run.confirm(&snap, t + 100).unwrap();
    d.run
        .retarget(&m, &d.model, &snap, d.book.unwrap())
        .unwrap();
    assert!(d.run.withdrawals.is_empty());
    assert_eq!(d.run.queue.len(), 1);
    let (ids, _) = d
        .run
        .place_batch(&m, &d.model, &snap, d.book.unwrap(), 7)
        .unwrap()
        .unwrap();
    assert_eq!(ids.len(), 1);
    assert!(!p.ids.contains(&ids[0]));
    let old = d.run.ledger.order(&p.ids[3]).unwrap();
    let retry = d.run.ledger.order(&ids[0]).unwrap();
    assert_eq!(
        (old.side, old.price, old.qty),
        (retry.side, retry.price, retry.qty)
    );
    assert_eq!(d.run.ledger.active().count(), 7);
    for (i, id) in p.ids.iter().enumerate().filter(|(i, _)| *i != 3) {
        assert_eq!(d.run.ledger.order(id).unwrap().oid, Some(4400 + i as u64));
    }
}

#[test]
fn missing_sibling_has_a_bounded_second_probe_without_canceling_confirmed_orders() {
    let (_dir, mut d, b, snap, p) = placement(2);
    let t = d.run.last_sync;
    d.run
        .outcomes(&p, &[Outcome::Resting(7201), Outcome::Unknown])
        .unwrap();
    let held = d.run.ledger.available(&snap.account).unwrap();
    for elapsed in [12_000, 45_000, 71_000, 100_000] {
        let at = t + elapsed;
        d.book.as_mut().unwrap().at = at;
        d.order_read_failed(at).unwrap();
        assert!(d.run.withdrawals.is_empty());
        assert_ne!(d.run.access(&b, at, true), Access::Trading);
        assert_eq!(d.run.ledger.available(&snap.account).unwrap(), held);
        assert!(d.verified.is_none());
    }
    let at = t + 106_000;
    d.book.as_mut().unwrap().at = at;
    d.order_read_failed(at).unwrap();
    assert!(d.run.withdrawals.contains(&p.ids[0]));
    assert_eq!(d.run.ledger.order(&p.ids[1]).unwrap().phase, Phase::Unknown);
}

#[test]
fn address_allowance_splits_the_seven_levels_without_allocating_when_zero() {
    let (_dir, mut d, _, mut snap, p) = placement(3);
    let m = mainnet_fixture();
    let t = d.run.last_sync;
    d.run
        .outcomes(
            &p,
            &[
                Outcome::Resting(51),
                Outcome::Resting(52),
                Outcome::Resting(53),
            ],
        )
        .unwrap();
    let mut proof = evidence(&d);
    proof.start_ms = d.run.started;
    snap.open = proof.statuses.iter().map(|s| s.order.clone()).collect();
    d.run.audit(&m, &proof).unwrap();
    snap.account = d.run.ledger.simulated_account();
    d.run.confirm(&snap, t + 100).unwrap();
    let before = serde_json::to_vec(&d.run).unwrap();
    assert!(
        d.run
            .place_batch(&m, &d.model, &snap, d.book.unwrap(), 0)
            .unwrap()
            .is_none()
    );
    assert_eq!(serde_json::to_vec(&d.run).unwrap(), before);
    let (ids, _) = d
        .run
        .place_batch(&m, &d.model, &snap, d.book.unwrap(), 8)
        .unwrap()
        .unwrap();
    assert_eq!(ids.len(), 4);
    assert!(d.run.queue.is_empty());
    assert_eq!(d.run.ledger.active().count(), 7);
    assert!(ids.iter().all(|id| !p.ids.contains(id)));
}

#[test]
fn a_hard_rejection_pauses_but_does_not_erase_accepted_or_unresolved_members() {
    let (_dir, mut d, b, _, p) = placement(3);
    let t = d.run.last_sync;
    d.run
        .outcomes(
            &p,
            &[
                Outcome::Resting(8104),
                Outcome::RejectedPause,
                Outcome::Unknown,
            ],
        )
        .unwrap();
    d.run = restart(&mut d, "receipt");
    assert_eq!(d.run.authority.intent(), Intent::Paused);
    assert_eq!(d.run.ledger.order(&p.ids[0]).unwrap().oid, Some(8104));
    assert!(d.run.withdrawals.contains(&p.ids[0]));
    assert_eq!(d.run.ledger.order(&p.ids[1]).unwrap().phase, Phase::Closed);
    assert_eq!(d.run.ledger.order(&p.ids[2]).unwrap().phase, Phase::Unknown);
    assert!(d.run.backoff.contains_key(&p.ids[2]));
    assert_ne!(d.run.access(&b, t + 30, true), Access::Trading);
}

#[test]
fn a_receipt_reusing_a_closed_order_id_cannot_overwrite_its_original_owner() {
    let (_dir, mut d, _, _, p) = placement(2);
    let closed = d.run.ledger.order_by_oid(104).unwrap().clone();
    assert_eq!(closed.phase, Phase::Closed);
    d.run
        .outcomes(&p, &[Outcome::Resting(104), Outcome::Resting(8105)])
        .unwrap();
    assert_eq!(d.run.ledger.order_by_oid(104).unwrap(), &closed);
    assert_eq!(d.run.ledger.order(&p.ids[0]).unwrap().phase, Phase::Unknown);
    assert!(d.run.backoff.contains_key(&p.ids[0]));
    assert_eq!(d.run.ledger.order_by_oid(8105).unwrap().id, p.ids[1]);
}
