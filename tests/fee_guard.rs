//! In-memory exchange fixtures. No live transport or signing.
use hype_grid::{
    BAR_MS,
    ledger::{Due, Fill, Ledger, Limits, Lot, Purpose, Risk, Token},
    market::{
        Side::{self, Buy, Sell},
        mainnet_fixture,
    },
    planner::Book,
    signal::Signal,
};
use rust_decimal::{Decimal as D, dec};

fn signal(bar: i64) -> Signal {
    Signal {
        market: "@107".into(),
        close_ms: bar * BAR_MS,
        close: dec!(82),
        center: 82.,
        step: 0.012,
        candidate_center: 82.,
        candidate_step: 0.012,
        trend: 0,
        side: 0,
        stage: Default::default(),
        reason: Default::default(),
        rebuild: false,
        dip_release: false,
        atr_pct: 1.,
        bb_lower: 80.,
        bb_upper: 84.,
        er: 0.,
        bids: [dec!(81), dec!(80), dec!(79), dec!(78)],
        asks: [dec!(83), dec!(84), dec!(85), dec!(86)],
        edge: 0.,
        since: 0,
        safe: 0,
        guard_quiet: 0,
        quiet: 0,
        established: true,
    }
}

fn book(bar: i64) -> Book {
    Book {
        bid: dec!(81.99),
        ask: dec!(82.01),
        at: bar * BAR_MS,
    }
}

fn lot(time: i64, qty: D, price: D) -> Lot {
    Lot {
        source: time.to_string(),
        time,
        qty,
        cost: qty * price,
    }
}

fn live(maximum: D, lots: Vec<Lot>) -> Ledger {
    let limits = Limits {
        maximum,
        ..Limits::simulation()
    };
    let mut l = Ledger::new_live("offline:fee".into(), limits, lots).unwrap();
    l.observe(&signal(1), true, false).unwrap();
    l
}

fn open(l: &mut Ledger, oid: u64, side: Side, price: D, qty: D) -> Result<String, Risk> {
    let a = l.simulated_account();
    let due = Due {
        side,
        price,
        qty,
        time: BAR_MS,
        purpose: Purpose::Grid,
    };
    let id = l.prepare(&mainnet_fixture(), &a, book(1).bounds(l), due)?;
    l.dispatch_checked(&id, &a)?;
    l.ack(&id, oid)?;
    Ok(id)
}

fn trade(l: &mut Ledger, id: &str, tid: u64, qty: D, fee: D, token: Token) -> Result<bool, Risk> {
    let o = l.order(id).unwrap();
    let f = Fill {
        oid: o.oid.unwrap(),
        tid,
        time: BAR_MS + 1,
        side: o.side,
        price: o.price,
        qty,
        fee,
        token,
    };
    l.fill(id, f)
}

#[test]
fn gross_quantity_that_would_touch_either_boundary_is_rejected() {
    let mut l = live(dec!(3), vec![lot(1, D::ONE, dec!(60))]);
    assert_eq!(open(&mut l, 1, Buy, dec!(81), D::ONE), Err(Risk::Funds));
    assert_eq!(open(&mut l, 2, Sell, dec!(83), D::ONE), Err(Risk::Funds));
    assert_eq!(l.active().count(), 0);
    let mut a = l.simulated_account();
    a.manual_buys = D::ONE;
    a.manual_cost = dec!(81);
    a.free_cash -= a.manual_cost;
    assert_eq!(l.available(&a), Err(Risk::Funds));
    let mut a = l.simulated_account();
    a.manual_sells = D::ONE;
    a.free_hype -= D::ONE;
    assert_eq!(l.available(&a), Err(Risk::Funds));
}

#[test]
fn maximum_rebate_and_fee_reach_exact_limits_after_restart() {
    for (side, px, fee, expected) in [
        (Buy, dec!(81), dec!(-0.0004), dec!(3.0008)),
        (Sell, dec!(83), dec!(0.0004), D::ONE),
    ] {
        let mut l = live(dec!(3.0008), vec![lot(1, dec!(1.0004), dec!(60))]);
        let id = open(&mut l, 1, side, px, D::ONE).unwrap();
        let before = l.clone();
        assert_eq!(
            trade(&mut l, &id, 1, D::ONE, fee * D::TWO, Token::HYPE),
            Err(Risk::Fill)
        );
        assert_eq!(l, before);
        for usdc in [px * dec!(0.0004), px * dec!(-0.0004)] {
            let mut copy = l.clone();
            let over = usdc
                + if usdc > D::ZERO {
                    dec!(0.000001)
                } else {
                    dec!(-0.000001)
                };
            assert_eq!(
                trade(&mut copy, &id, 1, D::ONE, over, Token::USDC),
                Err(Risk::Fill)
            );
            assert_eq!(copy, before);
            assert_eq!(
                trade(&mut copy, &id, 1, D::ONE, usdc, Token::USDC),
                Ok(true)
            );
            assert_eq!(
                copy.cash(),
                before.cash() + if side == Buy { -px } else { px } - usdc
            );
        }
        let mut saved = serde_json::to_value(&l).unwrap();
        let mut restored: Ledger = serde_json::from_value(saved.clone()).unwrap();
        saved.as_object_mut().unwrap().remove("live");
        assert!(serde_json::from_value::<Ledger>(saved).is_err());
        assert_eq!(restored, l);
        assert_eq!(
            trade(&mut restored, &id, 1, D::ONE, fee, Token::HYPE),
            Ok(true)
        );
        assert_eq!(restored.hype(), expected);
        let rows = restored
            .grid(
                &mainnet_fixture(),
                &restored.simulated_account(),
                book(1),
                &signal(1),
            )
            .unwrap();
        assert!(rows.iter().all(|r| r.side != side));
    }
}

#[test]
fn grid_counts_manual_reported_and_unreported_exposure_once() {
    let mut l = live(dec!(5), vec![lot(1, dec!(2), dec!(60))]);
    let m = mainnet_fixture();
    let mut a = l.simulated_account();
    a.manual_sells = dec!(0.5);
    a.manual_buys = dec!(0.5);
    a.manual_cost = dec!(40);
    a.free_hype -= a.manual_sells;
    a.free_cash -= a.manual_cost;
    let rows = l.grid(&m, &a, book(1), &signal(1)).unwrap();
    assert_eq!(rows.len(), 8);
    for side in [Buy, Sell] {
        assert_eq!(
            rows.iter()
                .filter(|r| r.side == side)
                .map(|r| r.qty)
                .sum::<D>(),
            dec!(1.49)
        );
    }
    let mut reported = a.clone();
    for (i, row) in rows.into_iter().enumerate() {
        let oid = i as u64 + 1;
        match row.side {
            Sell => reported.free_hype -= row.qty,
            Buy => reported.free_cash -= row.price * row.qty,
        }
        reported.reported.push(oid);
        let id = l.prepare(&m, &a, book(1).bounds(&l), row).unwrap();
        l.dispatch_checked(&id, &a).unwrap();
        l.ack(&id, oid).unwrap();
    }
    let funds = l.available(&reported).unwrap();
    assert_eq!(l.available(&a), Ok(funds));
    assert_eq!(
        (funds.locked_hype, funds.hype, funds.room),
        (dec!(1.490596), dec!(0.009204), dec!(0.009204))
    );
    // Other exchange holds leave only the fee budget, including the manual order.
    reported.free_hype = dec!(0.000796);
    assert_eq!(l.available(&reported).unwrap().hype, D::ZERO);
    reported.free_hype -= dec!(0.000001);
    assert_eq!(l.available(&reported), Err(Risk::Funds));
}

#[test]
fn fee_must_also_clear_the_next_fifo_lot_floor() {
    let mut l = live(
        dec!(5),
        vec![lot(1, D::ONE, dec!(60)), lot(2, D::ONE, dec!(100))],
    );
    assert_eq!(open(&mut l, 1, Sell, dec!(83), D::ONE), Err(Risk::Cost));
}

#[test]
fn near_asks_share_only_the_fifo_prefix_including_fee_reservations() {
    let mut l = live(
        dec!(5),
        vec![lot(1, dec!(0.65), dec!(60)), lot(2, D::ONE, dec!(85))],
    );
    let existing = open(&mut l, 1, Sell, dec!(90), dec!(0.20)).unwrap();
    trade(&mut l, &existing, 1, dec!(0.10), D::ZERO, Token::USDC).unwrap();
    let m = mainnet_fixture();
    let asks = |l: &Ledger| {
        l.grid(&m, &l.simulated_account(), book(1), &signal(1))
            .unwrap()
            .into_iter()
            .filter(|d| d.side == Sell)
            .collect::<Vec<_>>()
    };
    let rows = asks(&l);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[2].price, dec!(86));
    assert_eq!(rows[0].qty + rows[1].qty, dec!(0.44));
    l.terminal(&existing, 1, dec!(0.10)).unwrap();
    let rows = asks(&l);
    assert_eq!(
        rows.iter().map(|r| r.qty).collect::<Vec<_>>(),
        [dec!(0.18), dec!(0.18), dec!(0.18), D::ONE]
    );
    for (i, row) in rows.into_iter().enumerate() {
        let id = open(&mut l, i as u64 + 2, Sell, row.price, row.qty).unwrap();
        let order = l.order(&id).unwrap();
        assert_eq!(order.lots.len(), if i == 3 { 2 } else { 1 });
        assert_eq!(order.lots[0].source, "1");
        for a in &order.lots {
            let source = l.lots().iter().find(|lot| lot.source == a.source).unwrap();
            assert!(order.price >= source.floor(l.limits()));
        }
    }
    assert_eq!(
        l.available(&l.simulated_account()).unwrap().locked_hype,
        dec!(1.540616)
    );
}

#[test]
fn grid_never_skips_an_expensive_fifo_head_or_borrows_the_next_lot_for_fees() {
    let m = mainnet_fixture();
    for (first, second, expected) in [
        (lot(1, dec!(0.13), dec!(60)), lot(2, D::ONE, dec!(100)), 0),
        (lot(1, D::ONE, dec!(100)), lot(2, D::ONE, dec!(60)), 0),
        (lot(1, D::ONE, dec!(85)), lot(2, D::ONE, dec!(60)), 1),
    ] {
        let l = live(dec!(5), vec![first, second]);
        let rows = l
            .grid(&m, &l.simulated_account(), book(1), &signal(1))
            .unwrap();
        let asks = rows.iter().filter(|r| r.side == Sell).collect::<Vec<_>>();
        assert_eq!(asks.len(), expected);
        if let Some(row) = asks.first() {
            assert_eq!((row.price, row.qty), (dec!(86), dec!(1.99)));
        }
    }
}

#[test]
fn minimum_bid_rounds_up_before_a_hype_fee_and_respects_rebate_room() {
    let m = mainnet_fixture();
    let s = Signal {
        bids: [dec!(66); 4],
        ..signal(1)
    };
    for (fee, qty) in [(D::ZERO, dec!(0.16)), (dec!(0.0004), dec!(0.17))] {
        let maximum = D::ONE + qty * (D::ONE + fee);
        let limits = Limits {
            fee,
            maximum,
            ..Limits::simulation()
        };
        let mut l = Ledger::new_live("offline:minimum".into(), limits, vec![]).unwrap();
        l.observe(&s, true, false).unwrap();
        let mut a = l.simulated_account();
        a.total_hype += dec!(0.000001);
        assert!(l.grid(&m, &a, book(1), &s).unwrap().is_empty());
        let rows = l.grid(&m, &l.simulated_account(), book(1), &s).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].qty, qty);
        let id = open(&mut l, 1, Buy, dec!(66), qty).unwrap();
        trade(&mut l, &id, 1, qty, qty * fee, Token::HYPE).unwrap();
        let net = m.quantity(l.lots()[0].qty).unwrap();
        assert_eq!(net, dec!(0.16));
        assert!(net * dec!(66) >= hype_grid::ledger::MIN_ORDER);
    }
}

#[test]
fn partial_fills_release_only_their_own_unused_hype_reserve() {
    let mut l = live(
        dec!(5),
        vec![
            lot(1, dec!(1.0004), dec!(60)),
            lot(2, dec!(1.0004), dec!(70)),
        ],
    );
    let first = open(&mut l, 1, Sell, dec!(83), D::ONE).unwrap();
    let second = open(&mut l, 2, Sell, dec!(84), D::ONE).unwrap();
    assert_eq!(l.order(&second).unwrap().lots[0].source, "2");
    l.cancel(&first, 1).unwrap();
    l.terminal(&first, 1, D::ONE).unwrap();
    trade(&mut l, &first, 1, dec!(0.25), dec!(-0.0001), Token::HYPE).unwrap();
    trade(&mut l, &first, 2, dec!(0.25), dec!(0.0083), Token::USDC).unwrap();
    assert_eq!(l.order(&first).unwrap().lots[0].qty, dec!(0.5002));
    let mut l: Ledger = serde_json::from_slice(&serde_json::to_vec(&l).unwrap()).unwrap();
    trade(&mut l, &second, 1, D::ONE, dec!(0.0004), Token::HYPE).unwrap();
    assert_eq!(l.lots(), &[lot(1, dec!(0.5005), dec!(60))]);
    trade(&mut l, &first, 3, dec!(0.5), dec!(0.0002), Token::HYPE).unwrap();
    assert_eq!(l.lots(), &[lot(1, dec!(0.0003), dec!(60))]);
    assert_eq!(l.active().count(), 0);
}

#[test]
fn pairs_round_down_after_reserving_the_worst_case_on_either_side() {
    for (side, px, pair, lots) in [
        (Buy, dec!(81), Sell, vec![]),
        (Sell, dec!(83), Buy, vec![lot(1, dec!(1.0004), dec!(60))]),
    ] {
        let mut l = live(dec!(2.0004), lots);
        let id = open(&mut l, 1, side, px, D::ONE).unwrap();
        trade(&mut l, &id, 1, D::ONE, D::ZERO, Token::USDC).unwrap();
        l.observe(&signal(2), true, false).unwrap();
        let id = l
            .prepare_pair(
                &mainnet_fixture(),
                &l.simulated_account(),
                book(2),
                &signal(2),
                pair,
            )
            .unwrap()
            .unwrap();
        assert_eq!(l.order(&id).unwrap().qty, dec!(0.99));
        assert_eq!(l.obligations()[0].qty, dec!(0.01));
    }
}

#[test]
fn known_oids_include_zero_fill_closed_orders() {
    let mut l = live(dec!(5), vec![]);
    let id = open(&mut l, 7, Buy, dec!(81), D::ONE).unwrap();
    l.cancel(&id, 7).unwrap();
    l.terminal(&id, 7, D::ZERO).unwrap();
    open(&mut l, 8, Buy, dec!(80), D::ONE).unwrap();
    let mut ids: Vec<_> = l.known_oids().collect();
    ids.sort_unstable();
    assert_eq!(ids, [7, 8]);
}

#[test]
fn opening_inventory_rejects_unknown_fields() {
    let mut value = serde_json::to_value(lot(1, D::ONE, dec!(60))).unwrap();
    value["live"] = false.into();
    assert!(serde_json::from_value::<Lot>(value).is_err());
}
