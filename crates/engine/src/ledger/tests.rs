use super::*;
use crate::{
    market::mainnet_fixture,
    planner::{Book, diff_orders},
    range::RangeGrid,
};

fn ledger(lots: Vec<Lot>) -> Ledger {
    Ledger::new("test-opening".into(), Limits::simulation(), lots).unwrap()
}

fn signal() -> Signal {
    let mut model = crate::signal::Model::new("@107");
    for i in 0..=crate::WARMUP as u64 {
        let bar = crate::simulation::synthetic(i);
        model.push(bar.clone(), bar.close_ms()).unwrap();
    }
    model.signal().unwrap().clone()
}

fn bid_fixture() -> (Ledger, Book, Due) {
    let mut l = ledger(vec![]);
    let mut s = signal();
    s.side = 0;
    s.dip_release = false;
    l.observe(&s, true, false).unwrap();
    let book = Book {
        bid: dec!(64),
        ask: dec!(66),
        at: s.close_ms,
    };
    let due = Due {
        side: Side::Buy,
        price: dec!(60),
        qty: dec!(0.2),
        time: book.at,
        purpose: Purpose::Grid,
    };
    (l, book, due)
}

#[test]
fn only_a_placement_without_exchange_evidence_can_expire() {
    let (mut l, book, due) = bid_fixture();
    let id = l
        .prepare(
            &mainnet_fixture(),
            &l.simulated_account(),
            book.bounds(&l),
            due,
        )
        .unwrap();
    assert!(!l.order(&id).unwrap().unacknowledged());
    assert_eq!(l.ack(&id, 42), Err(Risk::Conflict));
    l.dispatch(&id).unwrap();
    let pending = l.order(&id).unwrap().clone();
    assert!(pending.unacknowledged());
    for evidence in [
        Order {
            oid: Some(42),
            ..pending.clone()
        },
        Order {
            terminal: Some(ZERO),
            ..pending.clone()
        },
        Order {
            filled: dec!(0.01),
            ..pending.clone()
        },
    ] {
        assert!(!evidence.unacknowledged());
    }
    l.ack(&id, 42).unwrap();
    let before = l.available(&l.simulated_account()).unwrap().locked_cash;
    assert!(before > ZERO);
    assert_eq!(l.undo_cancel(&id), Err(Risk::Conflict));
    l.cancel(&id, 42).unwrap();
    l.undo_cancel(&id).unwrap();
    assert_eq!(l.order(&id).unwrap().phase, Phase::Open);
    assert_eq!(
        l.available(&l.simulated_account()).unwrap().locked_cash,
        before
    );
}

#[test]
fn only_an_exact_unfilled_match_preserves_the_queue_position() {
    let (mut l, book, due) = bid_fixture();
    let id = l
        .prepare(
            &mainnet_fixture(),
            &l.simulated_account(),
            book.bounds(&l),
            due.clone(),
        )
        .unwrap();
    l.dispatch(&id).unwrap();
    l.ack(&id, 1).unwrap();
    let order = l.order(&id).unwrap();
    let changed = vec![
        Due {
            side: Side::Sell,
            ..due.clone()
        },
        Due {
            price: dec!(59),
            ..due.clone()
        },
        Due {
            qty: dec!(0.19),
            ..due.clone()
        },
        Due {
            purpose: Purpose::Support,
            ..due.clone()
        },
    ];
    assert_eq!(
        diff_orders([order], changed.clone()),
        (changed.clone(), vec![order])
    );
    let mut targets = changed.clone();
    targets.push(Due {
        time: book.at + 1,
        ..due.clone()
    });
    assert_eq!(diff_orders([order], targets), (changed, vec![]));
    let partial = Order {
        filled: dec!(0.01),
        ..order.clone()
    };
    assert_eq!(
        diff_orders([&partial], vec![due.clone()]),
        (vec![due], vec![&partial])
    );
}

#[test]
fn support_filters_off_band_and_crossed_prices_and_prefers_normal_funding() {
    let (mut l, _, _) = bid_fixture();
    let market = mainnet_fixture();
    let funds = l.available(&l.simulated_account()).unwrap();
    l.support_grid = Some(([dec!(19), dec!(181), dec!(65), dec!(63)], dec!(0.01)));
    assert_eq!(l.support_bid(&market, &funds, dec!(65)), Ok(None));
    let restricted = Available {
        cash: ZERO,
        ..funds
    };
    assert_eq!(
        l.support_bid(&market, &restricted, dec!(65))
            .unwrap()
            .unwrap()
            .0,
        dec!(63)
    );
}

#[test]
fn a_range_requires_a_fresh_book_and_the_current_unencumbered_generation() {
    let (mut l, book, _) = bid_fixture();
    let m = mainnet_fixture();
    let grid: RangeGrid = serde_json::from_value(serde_json::json!({
        "center":"65", "ratio":"1.01", "built":book.at, "hole":0, "last_fill":null
    }))
    .unwrap();
    let a = l.simulated_account();
    let blocked = Err(Risk::Protected);
    assert_eq!(grid.targets(&l, &m, &a, book), blocked);
    l.begin_range(grid);
    l.set_crash(true);
    assert_eq!(grid.targets(&l, &m, &a, book), blocked);
    l.set_crash(false);
    for at in [book.at - 1, book.at + crate::BAR_MS] {
        assert_eq!(grid.targets(&l, &m, &a, Book { at, ..book }), blocked);
    }
    let other = Market {
        sz_decimals: 3,
        ..m.clone()
    };
    assert_eq!(grid.targets(&l, &other, &a, book), blocked);
    let mut bounded = l.clone();
    bounded.limits.lower = dec!(64);
    bounded.limits.upper = dec!(66);
    let levels = grid.targets(&bounded, &m, &a, book).unwrap();
    assert_eq!(levels.len(), 1);
    assert_eq!(levels[0].price, dec!(64.356));
    let below = Book {
        bid: dec!(60),
        ask: dec!(61),
        ..book
    };
    assert!(grid.targets(&l, &m, &a, below).unwrap().is_empty());
    let bids = grid.targets(&l, &m, &a, book).unwrap();
    assert_eq!(bids.len(), 4);
    l.prepare(&m, &a, book.bounds(&l), bids[0].clone()).unwrap();
    assert_eq!(grid.targets(&l, &m, &a, book), blocked);
    let mut next = signal();
    next.close_ms = book.at + crate::BAR_MS;
    assert_eq!(l.observe(&next, true, false), Ok(true));
    assert_eq!(l.range(), Some(grid));
}

#[test]
fn recovery_rejects_ambiguous_ids_and_missing_order_funds() {
    let (mut l, book, due) = bid_fixture();
    let m = mainnet_fixture();
    let a = l.simulated_account();
    let id = l.prepare(&m, &a, book.bounds(&l), due.clone()).unwrap();
    l.dispatch(&id).unwrap();
    l.ack(&id, 42).unwrap();
    let order = l.order(&id).unwrap();
    for oid in [0, 42] {
        let duplicate = Order {
            id: "other".into(),
            oid: Some(oid),
            ..order.clone()
        };
        let rows = BTreeMap::from([
            (id.clone(), order.clone()),
            (duplicate.id.clone(), duplicate),
        ]);
        assert_eq!(Orders::try_from(rows), Err(Risk::Ownership));
    }
    let mut corrupt = l.clone();
    corrupt.cash = ZERO;
    assert!(matches!(corrupt.available(&a), Err(Risk::Funds)));
    let mut replay = l.clone();
    replay.serial = 0;
    let new = Due {
        price: dec!(59),
        ..due
    };
    assert_eq!(
        replay.prepare(&m, &a, book.bounds(&replay), new),
        Err(Risk::Conflict)
    );
    l.orders.update(&id).unwrap().phase = Phase::Unknown;
    assert_eq!(l.ack(&id, 43), Err(Risk::Conflict));
}

#[test]
fn unsupported_steps_and_unestablished_grids_never_unlock_support() {
    let mut s = signal();
    s.side = 0;
    s.dip_release = false;
    for (step, established) in [(0.0, true), (1.0, true), (0.01, false)] {
        let mut l = ledger(vec![]);
        s.step = step;
        s.established = established;
        l.initial_equity = Some(dec!(125));
        l.observe(&s, true, false).unwrap();
        assert_eq!(l.support_grid, None);
        assert_eq!(l.initial_equity, Some(dec!(125)));
    }
    let (mut l, book, due) = bid_fixture();
    let sell = Due {
        side: Side::Sell,
        price: dec!(70),
        purpose: Purpose::Support,
        ..due
    };
    assert_eq!(
        l.prepare(
            &mainnet_fixture(),
            &l.simulated_account(),
            book.bounds(&l),
            sell
        ),
        Err(Risk::Funds)
    );
}

#[test]
fn opening_equity_uses_weighted_lot_cost_for_all_initial_inventory() {
    let l = ledger(vec![
        Lot {
            source: "first".into(),
            time: 1,
            qty: dec!(1),
            cost: dec!(50),
        },
        Lot {
            source: "second".into(),
            time: 2,
            qty: dec!(3),
            cost: dec!(270),
        },
    ]);
    assert_eq!(l.opening_equity(dec!(100)), dec!(880));
    assert_eq!(l.initial_equity_or(dec!(120)), dec!(880));
    assert_eq!(ledger(vec![]).opening_equity(dec!(100)), dec!(580));
}

#[test]
fn first_observation_freezes_equity_and_rejects_duplicate_or_stale_changes() {
    let mut l = ledger(vec![]);
    let mut s = signal();
    s.close = dec!(100);
    assert_eq!(l.observe(&s, true, false), Ok(true));
    assert_eq!(l.initial_equity, Some(dec!(580)));
    s.close = dec!(150);
    assert_eq!(l.observe(&s, true, false), Ok(false));
    s.close_ms -= crate::BAR_MS;
    assert_eq!(l.observe(&s, true, false), Err(Risk::Stale));
    s.close_ms += crate::BAR_MS * 2;
    assert_eq!(l.observe(&s, true, false), Ok(true));
    assert_eq!(l.initial_equity_or(dec!(200)), dec!(580));
}

#[test]
fn old_checkpoint_restores_without_freezing_a_new_baseline() {
    let mut l = ledger(vec![Lot {
        source: "opening".into(),
        time: 1,
        qty: dec!(2),
        cost: dec!(160),
    }]);
    let mut s = signal();
    l.observe(&s, true, false).unwrap();
    let mut checkpoint = serde_json::to_value(l).unwrap();
    checkpoint.as_object_mut().unwrap().remove("initial_equity");
    let mut restored: Ledger = serde_json::from_value(checkpoint).unwrap();
    assert_eq!(restored.initial_equity, None);
    assert_eq!(restored.initial_equity_or(dec!(100)), dec!(720));
    s.close_ms += crate::BAR_MS;
    s.close = dec!(150);
    restored.observe(&s, true, false).unwrap();
    assert_eq!(restored.initial_equity, None);
    assert_eq!(restored.initial_equity_or(dec!(200)), dec!(720));
}

fn reserved_sale() -> (Ledger, String, Fill) {
    let (_, book, _) = bid_fixture();
    let mut l = ledger(vec![Lot {
        source: "opening".into(),
        time: 1,
        qty: ONE,
        cost: dec!(50),
    }]);
    l.last_close = book.at;
    let sell = Due {
        side: Side::Sell,
        price: dec!(70),
        qty: dec!(0.2),
        time: book.at,
        purpose: Purpose::Grid,
    };
    let id = l
        .prepare(
            &mainnet_fixture(),
            &l.simulated_account(),
            book.bounds(&l),
            sell.clone(),
        )
        .unwrap();
    l.dispatch(&id).unwrap();
    l.ack(&id, 42).unwrap();
    let fill = Fill {
        oid: 42,
        tid: 1,
        time: book.at + 1,
        price: sell.price,
        qty: sell.qty,
        side: sell.side,
        fee: ZERO,
        token: Token::USDC,
    };
    (l, id, fill)
}

#[test]
fn sale_cannot_settle_against_a_missing_allocation_or_insufficient_lot() {
    let (l, id, f) = reserved_sale();
    let a = l.simulated_account();
    let mut short = l.clone();
    short.lots[0].qty = dec!(0.1);
    assert!(matches!(short.available(&a), Err(Risk::Funds)));
    let mut missing = l;
    missing.orders.update(&id).unwrap().lots.clear();
    for mut corrupt in [short, missing] {
        let before = corrupt.clone();
        assert_eq!(corrupt.fill(&id, f.clone()), Err(Risk::Funds));
        assert_eq!(corrupt, before);
    }
}

#[test]
fn support_skips_occupied_prices_and_accepts_a_noncompeting_sell() {
    let (mut l, _, f) = reserved_sale();
    let book = Book {
        bid: dec!(74),
        ask: dec!(76),
        at: f.time,
    };
    let m = mainnet_fixture();
    l.support_grid = Some(([f.price, dec!(69), dec!(68), dec!(67)], dec!(0.01)));
    l.cash = l.reserve();
    let a = l.simulated_account();
    let funds = l.available(&a).unwrap();
    let (price, qty) = l
        .support_bid(&m, &funds, book.mid().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(price, dec!(69));
    let bid = Due {
        side: Side::Buy,
        price,
        qty,
        time: book.at,
        purpose: Purpose::Support,
    };
    let mut oversized = bid.clone();
    oversized.qty += dec!(0.01);
    assert_eq!(
        l.prepare(&m, &a, book.bounds(&l), oversized),
        Err(Risk::Funds)
    );
    let id = l.prepare(&m, &a, book.bounds(&l), bid).unwrap();
    l.dispatch(&id).unwrap();
    assert_eq!(l.active().count(), 2);
}

fn carry_fixture() -> (Ledger, Book) {
    let mut l = Ledger::new_live(
        "test-carry".into(),
        Limits {
            cash: dec!(36),
            reserve: dec!(36),
            ..Limits::simulation()
        },
        vec![Lot {
            source: "held".into(),
            time: 1,
            qty: dec!(2),
            cost: dec!(140),
        }],
    )
    .unwrap();
    let bars = (0..grid_strategy::range::WINDOW as u64)
        .map(crate::simulation::synthetic)
        .collect::<Vec<_>>();
    let grid = RangeGrid::build(&bars).unwrap();
    l.last_close = grid.built();
    l.begin_range(grid);
    l.arm_carry();
    l.carry.as_mut().unwrap().funded = dec!(36);
    let mark = bars.last().unwrap().close;
    l.start_carry(mark).unwrap();
    let book = Book {
        bid: mark - dec!(0.001),
        ask: mark + dec!(0.001),
        at: grid.built(),
    };
    (l, book)
}

#[test]
fn dip_only_funds_verified_lower_rebuilds_and_refunds_partial_cancels() {
    let (mut l, b) = carry_fixture();
    let m = mainnet_fixture();
    let mark = b.mid().unwrap();
    assert!(
        l.carry_targets(mark, b.at, ONE)
            .unwrap()
            .iter()
            .all(|q| q.side == Side::Sell)
    );
    l.carry.as_mut().unwrap().allow_dip = true;
    let rows = l.carry_targets(mark, b.at, ONE).unwrap();
    let bid = rows.iter().find(|r| r.side == Side::Buy).unwrap().clone();
    let a = l.simulated_account();
    assert_eq!(
        l.prepare(&m, &a, b.bounds(&l), bid.clone()),
        Err(Risk::Protected)
    );
    l.approve_targets(&rows);
    let mut forged = bid.clone();
    forged.qty += dec!(0.01);
    assert_eq!(
        l.prepare(&m, &a, b.bounds(&l), forged),
        Err(Risk::Protected)
    );
    let id = l.prepare(&m, &a, b.bounds(&l), bid.clone()).unwrap();
    l.dispatch(&id).unwrap();
    l.ack(&id, 70).unwrap();
    assert!(l.carry_frozen() > ZERO);
    l.cancel(&id, 70).unwrap();
    let f = Fill {
        oid: 70,
        tid: 99,
        time: b.at + 1,
        side: Side::Buy,
        qty: dec!(0.05),
        price: bid.price,
        fee: dec!(0.00002),
        token: Token::HYPE,
    };
    assert!(l.fill(&id, f.clone()).unwrap());
    let mut r: Ledger = serde_json::from_slice(&serde_json::to_vec(&l).unwrap()).unwrap();
    r.check_carry().unwrap();
    assert!(!r.fill(&id, f.clone()).unwrap());
    assert_eq!(r.carry_funded(), dec!(36) - f.qty * f.price);
    assert!(r.carry_frozen() > ZERO);
    let next = crate::carry::Policy {
        bids: crate::carry::Bids::Flexible,
        levels: 3,
    };
    assert!(!r.switch_carry(next).unwrap());
    r.terminal(&id, 70, f.qty).unwrap();
    assert!(r.switch_carry(next).unwrap());
    assert_eq!(r.carry_frozen(), ZERO);
    assert_eq!(r.reserve(), r.cash());
    assert_eq!(r.available(&r.simulated_account()).unwrap().cash, ZERO);
}
#[test]
fn carry_net_sales_replenish_once_and_cannot_sell_idle_inventory() {
    let (mut l, b) = carry_fixture();
    l.carry.as_mut().unwrap().funded = ZERO;
    let rows = l.carry_targets(b.mid().unwrap(), b.at, ONE).unwrap();
    l.approve_targets(&rows);
    let ask = rows.iter().find(|q| q.side == Side::Sell).unwrap().clone();
    let id = l
        .prepare(
            &mainnet_fixture(),
            &l.simulated_account(),
            b.bounds(&l),
            ask.clone(),
        )
        .unwrap();
    l.dispatch(&id).unwrap();
    l.ack(&id, 71).unwrap();
    let f = Fill {
        oid: 71,
        tid: 100,
        time: b.at + 1,
        side: Side::Sell,
        qty: dec!(0.05),
        price: ask.price,
        fee: dec!(0.0005),
        token: Token::USDC,
    };
    assert!(l.fill(&id, f.clone()).unwrap());
    assert!(!l.fill(&id, f.clone()).unwrap());
    assert_eq!(l.carry_funded(), ask.price * f.qty - f.fee);
    assert!(l.hype() >= l.limits.base + l.carry_capital().unwrap().held);
    l.check_carry().unwrap();
}

#[test]
fn flexible_bids_unlock_small_cash_once_and_keep_the_same_sell_targets() {
    use crate::carry::{Bids, Policy, ticket};
    let (mut l, b) = carry_fixture();
    let mark = b.mid().unwrap();
    l.cash += ticket(&l.limits) * dec!(4.5);
    l.carry.as_mut().unwrap().capital = None;
    l.start_carry(mark).unwrap();
    let anchored = l.carry_capital().unwrap();
    assert!(anchored.parked > ZERO);
    let before = l.carry_targets(mark, b.at, dec!(10)).unwrap();
    let old_cash = l.cash();
    let saved = l.carry_funded();
    let policy = Policy {
        bids: Bids::Flexible,
        levels: 4,
    };
    assert!(l.switch_carry(policy).unwrap());
    assert!(!l.switch_carry(policy).unwrap());
    assert_eq!(l.carry_capital().unwrap().parked, ZERO);
    assert_eq!(
        l.available(&l.simulated_account()).unwrap().cash,
        old_cash - saved
    );
    let after = l.carry_targets(mark, b.at, dec!(10)).unwrap();
    let sells = |rows: &[Target]| {
        rows.iter()
            .filter(|r| r.side == Side::Sell)
            .map(|r| (r.price, r.qty))
            .collect::<Vec<_>>()
    };
    assert!(!sells(&before).is_empty());
    assert_eq!(sells(&before), sells(&after));
    let bids = |rows: &[Target]| {
        rows.iter()
            .filter(|r| r.side == Side::Buy)
            .map(|r| r.price * r.qty * (ONE + l.limits.fee))
            .sum::<D>()
    };
    assert!(bids(&after) > bids(&before));
    assert!(bids(&after) <= old_cash - saved);
    assert!(l.switch_carry(Policy::default()).unwrap());
    assert_eq!(l.carry_capital(), Some(anchored));
    assert_eq!((l.cash(), l.carry_funded()), (old_cash, saved));
    let mut legacy = serde_json::to_value(&l).unwrap();
    legacy["carry"].as_object_mut().unwrap().remove("policy");
    let restored: Ledger = serde_json::from_value(legacy).unwrap();
    assert_eq!(restored.carry_policy(), Some(Policy::default()));
    assert_eq!(restored.carry_capital(), Some(anchored));
    let large = dec!(300);
    assert_eq!(policy.parked(&l.limits, large), large);
}

#[test]
fn adopted_partial_order_keeps_its_identity_and_moves_the_new_vacancy() {
    let (mut l, b) = carry_fixture();
    let m = mainnet_fixture();
    let due = l
        .carry_targets(b.mid().unwrap(), b.at, ONE)
        .unwrap()
        .into_iter()
        .find(|d| d.side == Side::Sell)
        .unwrap();
    let mut original = due.purpose;
    if let QuotePurpose::Carry { ref mut built, .. } = original {
        *built += grid_strategy::BAR_MS;
    }
    l.approve_targets(std::slice::from_ref(&due));
    let id = l
        .prepare(&m, &l.simulated_account(), b.bounds(&l), due.clone())
        .unwrap();
    l.dispatch(&id).unwrap();
    l.ack(&id, 47).unwrap();
    let mut bars = (0..grid_strategy::range::WINDOW as u64)
        .map(crate::simulation::synthetic)
        .collect::<Vec<_>>();
    for bar in &mut bars {
        bar.start += grid_strategy::BAR_MS;
        bar.end += grid_strategy::BAR_MS;
    }
    l.last_close += grid_strategy::BAR_MS;
    l.begin_range(RangeGrid::build(&bars).unwrap());
    let fill = Fill {
        oid: 47,
        tid: 100,
        time: b.at + 1,
        side: Side::Sell,
        qty: dec!(0.02),
        price: due.price,
        fee: ZERO,
        token: Token::USDC,
    };
    l.fill(&id, fill.clone()).unwrap();
    let mut target = Due {
        purpose: original,
        ..due.clone()
    };
    l.rebind_carry(std::slice::from_ref(&target));
    assert_eq!(l.order(&id).unwrap().quote_purpose(), due.purpose);
    target.qty -= fill.qty;
    let mut different = target.clone();
    if let QuotePurpose::Carry { ref mut dip, .. } = different.purpose {
        *dip = ONE;
    }
    l.rebind_carry(&[different]);
    assert_eq!(l.order(&id).unwrap().quote_purpose(), due.purpose);
    l.rebind_carry(std::slice::from_ref(&target));
    let mut restored: Ledger = serde_json::from_slice(&serde_json::to_vec(&l).unwrap()).unwrap();
    assert_eq!(restored.order(&id).unwrap().oid, Some(47));
    assert_eq!(restored.order(&id).unwrap().quote_purpose(), original);
    let (new, cancel) = diff_orders(restored.active(), vec![target]);
    assert!(new.is_empty() && cancel.is_empty());
    assert!(!restored.fill(&id, fill.clone()).unwrap());
    restored
        .fill(
            &id,
            Fill {
                time: b.at + grid_strategy::BAR_MS + 2,
                tid: 101,
                ..fill
            },
        )
        .unwrap();
    let QuotePurpose::Carry { level, .. } = original else {
        unreachable!()
    };
    assert_eq!(restored.range.unwrap().0.vacancy(), level);
}
