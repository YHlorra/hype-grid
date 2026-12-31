//! Public, in-memory risk boundaries. All prices and exchange evidence are synthetic.
use grid_engine::{
    BAR_MS, HOUR_MS,
    authority::{AuthorityError, Backoff, Binding, Nonce, Preview, Probe, Terms},
    candle::{Candle, DataError},
    crash::{Circuit, Trigger},
    ledger::{Account, Due, Fill, Ledger, Limits, Lot, Phase, Purpose, Risk, Token},
    market::{
        Network, QuoteBounds,
        Side::{self, Buy, Sell},
        mainnet_fixture,
    },
    planner::{Book, should_cancel},
    signal::{Model, Reason, Signal, Stage},
};
use rust_decimal::{Decimal as D, dec};

const BOOK: Book = Book {
    bid: dec!(79),
    ask: dec!(81),
    at: BAR_MS,
};
const ONE: D = D::ONE;
const ZERO: D = D::ZERO;

fn signal() -> Signal {
    Signal {
        market: "@107".into(),
        close_ms: BAR_MS,
        close: dec!(80),
        center: 80.,
        step: 0.01,
        candidate_center: 80.,
        candidate_step: 0.01,
        trend: 0,
        side: 0,
        stage: Stage::Open,
        reason: Reason::None,
        rebuild: false,
        dip_release: false,
        atr_pct: 1.,
        bb_lower: 78.,
        bb_upper: 82.,
        er: 0.,
        bids: [dec!(79), dec!(78), dec!(77), dec!(76)],
        asks: [dec!(81), dec!(82), dec!(83), dec!(84)],
        edge: 0.,
        since: 0,
        safe: 0,
        guard_quiet: 0,
        quiet: 0,
        established: true,
    }
}

fn lot(source: &str) -> Lot {
    Lot {
        source: source.into(),
        time: 1,
        qty: ONE,
        cost: dec!(60),
    }
}

fn ledger_with(limits: Limits, lots: Vec<Lot>) -> Ledger {
    let mut l = Ledger::new("offline:boundaries".into(), limits, lots).unwrap();
    assert_eq!(l.observe(&signal(), true, false), Ok(true));
    l
}

fn ledger() -> Ledger {
    ledger_with(Limits::simulation(), vec![lot("a"), lot("b")])
}

fn due(side: Side, price: D) -> Due {
    Due {
        side,
        price,
        qty: ONE,
        time: BAR_MS,
        purpose: Purpose::Grid,
    }
}

fn prepare(l: &mut Ledger, d: Due) -> Result<String, Risk> {
    l.prepare(
        &mainnet_fixture(),
        &l.simulated_account(),
        BOOK.bounds(l),
        d,
    )
}

fn open(l: &mut Ledger, d: Due, oid: u64) -> String {
    let id = prepare(l, d).unwrap();
    l.dispatch(&id).unwrap();
    l.ack(&id, oid).unwrap();
    id
}

fn trade(oid: u64, side: Side, price: D) -> Fill {
    Fill {
        oid,
        tid: 1,
        time: BAR_MS,
        side,
        price,
        qty: ONE,
        fee: ZERO,
        token: Token::USDC,
    }
}

#[test]
fn checkpoint_rebuilds_only_consistent_order_and_fill_indexes() {
    use serde_json::{from_value, json, to_value};
    let mut l = ledger();
    let sold = open(&mut l, due(Sell, dec!(81)), 11);
    let bought = open(&mut l, due(Buy, dec!(79)), 12);
    let trade = trade(11, Sell, dec!(81));
    l.fill(&sold, trade.clone()).unwrap();
    l.terminal(&sold, 11, ONE).unwrap();
    let saved = to_value(&l).unwrap();
    let mut copy: Ledger = from_value(saved.clone()).unwrap();
    assert_eq!(copy, l);
    assert_eq!(copy.active().next().unwrap().id, bought);
    assert_eq!(copy.fill(&sold, trade), Ok(false));
    for (order, field, value) in [
        (&sold, "id", json!("wrong")),
        (&bought, "oid", json!(11)),
        (&bought, "oid", json!(0)),
    ] {
        let mut broken = saved.clone();
        broken["orders"][order][field] = value;
        assert!(from_value::<Ledger>(broken).is_err());
    }
    let mut broken = saved;
    broken["fills"]["11:1"]["tid"] = json!(2);
    assert!(from_value::<Ledger>(broken).is_err());
}

#[test]
fn malformed_support_must_not_override_the_current_market_or_regular_budget() {
    let mut l = ledger();
    let mut s = signal();
    s.close_ms += BAR_MS;
    s.bids = [dec!(19), dec!(181), dec!(81), dec!(78)];
    l.observe(&s, true, false).unwrap();
    let book = Book {
        at: s.close_ms,
        ..BOOK
    };
    for (side, price) in [(Buy, dec!(78)), (Sell, dec!(82))] {
        let request = Due {
            time: book.at,
            purpose: Purpose::Support,
            ..due(side, price)
        };
        assert_eq!(
            l.prepare(
                &mainnet_fixture(),
                &l.simulated_account(),
                book.bounds(&l),
                request
            ),
            Err(Risk::Funds)
        );
        assert_eq!(l.active().count(), 0);
    }
}

#[test]
fn limits_and_opening_lots_reject_ambiguous_or_unfunded_inventory() {
    let normal = Limits::simulation();
    for limits in [
        Limits {
            cash: dec!(-1),
            ..normal
        },
        Limits {
            upper: dec!(1000000001),
            ..normal
        },
        Limits {
            fee: dec!(0.0000000000001),
            ..normal
        },
        Limits {
            base: dec!(0.99),
            ..normal
        },
        Limits {
            maximum: ZERO,
            ..normal
        },
        Limits {
            reserve: dec!(481),
            ..normal
        },
        Limits {
            lower: ZERO,
            ..normal
        },
        Limits {
            lower: normal.upper,
            ..normal
        },
        Limits {
            fee: dec!(0.0501),
            ..normal
        },
        Limits {
            profit: dec!(1.01),
            ..normal
        },
    ] {
        assert_eq!(limits.validate(), Err(Risk::Limits), "{limits:?}");
    }
    assert_eq!(
        Limits {
            fee: dec!(0.05),
            profit: ONE,
            reserve: normal.cash,
            ..normal
        }
        .validate(),
        Ok(())
    );
    for bad in [
        Lot {
            time: 0,
            ..lot("b")
        },
        lot(" "),
        lot("a"),
        Lot {
            qty: -ONE,
            ..lot("b")
        },
        Lot {
            cost: -ONE,
            ..lot("b")
        },
        Lot {
            qty: ZERO,
            ..lot("b")
        },
        Lot {
            cost: ZERO,
            ..lot("b")
        },
        Lot {
            qty: dec!(15),
            ..lot("b")
        },
    ] {
        assert_eq!(
            Ledger::new("test".into(), normal.clone(), vec![lot("a"), bad]),
            Err(Risk::Limits)
        );
    }
    assert_eq!(Ledger::new(" ".into(), normal, vec![]), Err(Risk::Limits));
}

#[test]
fn contradictory_balances_and_manual_orders_block_reservations() {
    let l = ledger();
    let a = l.simulated_account();
    for bad in [
        Account {
            manual_buys: -ONE,
            ..a.clone()
        },
        Account {
            total_cash: dec!(1000000000001),
            ..a.clone()
        },
        Account {
            free_hype: dec!(4),
            ..a.clone()
        },
        Account {
            free_cash: dec!(481),
            ..a.clone()
        },
        Account {
            total_hype: ONE,
            free_hype: ONE,
            ..a.clone()
        },
        Account {
            total_cash: ONE,
            free_cash: ONE,
            ..a.clone()
        },
        Account {
            manual_cost: ONE,
            ..a.clone()
        },
        Account {
            manual_buys: ONE,
            ..a.clone()
        },
    ] {
        assert_eq!(l.available(&bad), Err(Risk::Facts), "{bad:?}");
    }
    for overspent in [
        Account {
            manual_sells: dec!(2.01),
            ..a.clone()
        },
        Account {
            manual_buys: dec!(10),
            manual_cost: dec!(481),
            ..a
        },
    ] {
        assert_eq!(l.available(&overspent), Err(Risk::Funds));
    }
}

#[test]
fn invalid_releases_and_gaps_cannot_advance_the_decision_clock() {
    let mut l = ledger();
    let mut release = Signal {
        close_ms: 2 * BAR_MS,
        dip_release: true,
        rebuild: true,
        reason: Reason::Range,
        ..signal()
    };
    assert_eq!(l.observe(&release, true, false), Err(Risk::Facts));
    let down = Signal {
        close_ms: 2 * BAR_MS,
        side: -1,
        stage: Stage::Confirmed,
        ..signal()
    };
    let id = prepare(&mut l, due(Buy, dec!(75))).unwrap();
    assert_eq!(l.observe(&down, true, false), Ok(true));
    assert_eq!(l.dispatch(&id), Err(Risk::Protected));
    assert_eq!(prepare(&mut l, due(Sell, dec!(85))), Err(Risk::Protected));
    release.close_ms += BAR_MS;
    let before = l.clone();
    for bad in [
        Signal {
            side: -1,
            ..release.clone()
        },
        Signal {
            rebuild: false,
            ..release.clone()
        },
        Signal {
            reason: Reason::Failed,
            ..release.clone()
        },
    ] {
        assert_eq!(l.observe(&bad, true, false), Err(Risk::Facts));
    }
    assert_eq!(l.observe(&signal(), true, false), Err(Risk::Stale));
    release.close_ms += BAR_MS;
    assert_eq!(l.observe(&release, true, false), Err(Risk::Stale));
    assert_eq!(l, before);
}

#[test]
fn reservation_checks_time_bounds_price_notional_and_exposure_before_mutation() {
    let mut l = Ledger::new("test".into(), Limits::simulation(), vec![]).unwrap();
    let buy = due(Buy, dec!(75));
    assert_eq!(prepare(&mut l, buy.clone()), Err(Risk::Protected));
    l.observe(&signal(), true, false).unwrap();
    let before = l.clone();
    for time in [BAR_MS - 1, 2 * BAR_MS] {
        assert_eq!(prepare(&mut l, Due { time, ..buy }), Err(Risk::Protected));
    }
    let bounds = BOOK.bounds(&l);
    for bad in [
        QuoteBounds {
            best_bid: -ONE,
            ..bounds
        },
        QuoteBounds {
            best_ask: -ONE,
            ..bounds
        },
        QuoteBounds {
            min_price: ONE,
            ..bounds
        },
        QuoteBounds {
            max_price: dec!(181),
            ..bounds
        },
    ] {
        assert_eq!(
            l.prepare(&mainnet_fixture(), &l.simulated_account(), bad, buy.clone()),
            Err(Risk::Quote)
        );
    }
    for bad in [
        due(Buy, -ONE),
        Due { qty: -ONE, ..buy },
        due(Buy, dec!(80)),
        due(Sell, dec!(80)),
        Due {
            qty: dec!(0.13),
            ..buy
        },
    ] {
        assert_eq!(prepare(&mut l, bad), Err(Risk::Quote));
    }
    let mut full = l.simulated_account();
    full.total_hype = dec!(16);
    assert_eq!(
        l.prepare(&mainnet_fixture(), &full, bounds, buy.clone()),
        Err(Risk::Funds)
    );
    assert_eq!(l, before);
    // Exactly 10.50 USDC and the final millisecond of the decision window.
    let id = prepare(
        &mut l,
        Due {
            qty: dec!(0.14),
            time: 2 * BAR_MS - 1,
            ..buy
        },
    )
    .unwrap();
    assert_eq!(
        l.available(&l.simulated_account()).unwrap().locked_cash,
        dec!(10.5042)
    );
    assert_eq!(prepare(&mut l, buy), Err(Risk::Quote));
    l.rejected(&id).unwrap();
    assert_eq!(l.order(&id).unwrap().remaining(), ZERO);
    assert_eq!(l.rejected(&id), Err(Risk::Conflict));
}

#[test]
fn dispatch_rechecks_crash_reserve_and_other_unknown_actions() {
    let mut l = ledger();
    let first = prepare(&mut l, due(Buy, dec!(76))).unwrap();
    let next = prepare(&mut l, due(Buy, dec!(75))).unwrap();
    l.set_crash(true);
    assert_eq!(l.dispatch(&first), Err(Risk::Protected));
    l.set_crash(false);
    let mut a = l.simulated_account();
    a.free_cash = dec!(271.0603);
    assert_eq!(l.dispatch_checked(&first, &a), Err(Risk::Funds));
    assert_eq!(l.order(&first).unwrap().phase, Phase::Prepared);
    a.free_cash = dec!(271.0604);
    l.dispatch_checked(&first, &a).unwrap();
    assert_eq!(l.dispatch(&next), Err(Risk::Uncertain));
    l.rejected(&first).unwrap();
    l.dispatch(&next).unwrap();
    assert_eq!(
        l.available(&l.simulated_account()).unwrap().locked_cash,
        dec!(75.03)
    );
}

#[test]
fn acknowledgements_and_cumulative_fills_must_match_the_order() {
    let mut l = ledger();
    let bid = open(&mut l, due(Buy, dec!(75)), 1);
    let ask = prepare(&mut l, due(Sell, dec!(85))).unwrap();
    assert_eq!(l.ack(&ask, 2), Err(Risk::Conflict));
    l.dispatch(&ask).unwrap();
    for oid in [0, 1] {
        assert_eq!(l.ack(&ask, oid), Err(Risk::Conflict));
    }
    assert_eq!(l.order_by_oid(1).unwrap().id, bid);
    l.ack(&ask, 2).unwrap();
    l.cancel(&ask, 2).unwrap();
    let partial = Fill {
        qty: dec!(0.5),
        ..trade(2, Sell, dec!(85))
    };
    assert_eq!(l.fill(&ask, partial), Ok(true));
    let before = l.clone();
    assert_eq!(l.cancel(&ask, 2), Err(Risk::Ownership));
    assert_eq!(l.terminal(&ask, 1, ONE), Err(Risk::Ownership));
    for bad in [dec!(0.49), dec!(1.01)] {
        assert_eq!(l.terminal(&ask, 2, bad), Err(Risk::Conflict));
    }
    assert_eq!(l, before);
    l.terminal(&ask, 2, dec!(0.5)).unwrap();
    assert_eq!(
        l.fill(
            &ask,
            Fill {
                tid: 2,
                qty: dec!(0.1),
                ..trade(2, Sell, dec!(85))
            }
        ),
        Err(Risk::Fill)
    );
    assert_eq!(l.excess(dec!(80)), dec!(2.5));
}

#[test]
fn malformed_trades_do_not_consume_a_trade_id_or_change_balances() {
    let mut l = ledger();
    let id = open(&mut l, due(Buy, dec!(75)), 1);
    let ask = open(&mut l, due(Sell, dec!(85)), 2);
    let f = trade(1, Buy, dec!(75));
    let before = l.clone();
    assert_eq!(l.fill(&id, Fill { side: Sell, ..f }), Err(Risk::Ownership));
    assert_eq!(l.fill(&ask, trade(2, Sell, dec!(84.999))), Err(Risk::Fill));
    for bad in [
        Fill {
            time: BAR_MS - 1,
            ..f
        },
        Fill { tid: 0, ..f },
        Fill { price: -ONE, ..f },
        Fill { qty: -ONE, ..f },
        Fill {
            fee: dec!(0.0000000000001),
            ..f
        },
        Fill { qty: ZERO, ..f },
        Fill { price: ZERO, ..f },
        Fill {
            qty: dec!(1.01),
            ..f
        },
        Fill {
            price: dec!(75.001),
            ..f
        },
        Fill { fee: dec!(75), ..f },
    ] {
        assert_eq!(l.fill(&id, bad), Err(Risk::Fill));
        assert_eq!(l, before);
    }
    assert_eq!(l.fill(&id, f), Ok(true));
    assert_eq!((l.cash(), l.hype()), (dec!(405), dec!(4)));
}

#[test]
fn buy_cannot_create_duplicate_lots_overdraw_cash_or_exceed_the_cap_with_a_rebate() {
    let normal = Limits::simulation();
    for (limits, lots, fee, token) in [
        (normal.clone(), vec![lot("fill:1:1")], ZERO, Token::USDC),
        (
            Limits {
                cash: dec!(75.03),
                reserve: ZERO,
                ..normal
            },
            vec![],
            dec!(0.031),
            Token::USDC,
        ),
        (
            Limits {
                maximum: dec!(2),
                ..normal
            },
            vec![],
            dec!(-0.001),
            Token::HYPE,
        ),
    ] {
        let mut l = ledger_with(limits, lots);
        let id = open(&mut l, due(Buy, dec!(75)), 1);
        let before = l.clone();
        assert_eq!(
            l.fill(
                &id,
                Fill {
                    fee,
                    token,
                    ..trade(1, Buy, dec!(75))
                }
            ),
            Err(Risk::Funds)
        );
        assert_eq!(l, before);
    }
}

#[test]
fn sell_fees_cannot_borrow_inventory_from_another_locked_lot() {
    let mut l = ledger();
    let first = open(&mut l, due(Sell, dec!(85)), 1);
    let other = open(&mut l, due(Sell, dec!(86)), 2);
    assert_eq!(l.order(&other).unwrap().lots[0].source, "b");
    let before = l.clone();
    let fill = Fill {
        fee: dec!(0.001),
        token: Token::HYPE,
        ..trade(1, Sell, dec!(85))
    };
    assert_eq!(l.fill(&first, fill.clone()), Err(Risk::Funds));
    assert_eq!(l, before);
    l.terminal(&other, 2, ZERO).unwrap();
    assert_eq!(l.fill(&first, fill), Ok(true));
    assert_eq!(
        (l.lots()[0].qty, l.lots()[0].cost),
        (dec!(0.999), dec!(59.94))
    );
    let mut l = ledger();
    let id = open(
        &mut l,
        Due {
            qty: dec!(2),
            ..due(Sell, dec!(85))
        },
        3,
    );
    let rebate = Fill {
        fee: dec!(-0.001),
        token: Token::HYPE,
        ..trade(3, Sell, dec!(85))
    };
    assert_eq!(l.fill(&id, rebate), Ok(true));
    let a = l.available(&l.simulated_account()).unwrap();
    assert_eq!(
        (a.locked_hype, a.hype, l.obligations()[0].qty),
        (ONE, dec!(0.001), dec!(0.999))
    );
}

#[test]
fn grid_and_pairs_require_current_established_unprotected_decisions() {
    let mut l = ledger();
    let m = mainnet_fixture();
    let a = l.simulated_account();
    for bad in [
        Book { bid: ZERO, ..BOOK },
        Book {
            ask: BOOK.bid,
            ..BOOK
        },
        Book {
            ask: dec!(1000000001),
            ..BOOK
        },
    ] {
        assert_eq!(l.grid(&m, &a, bad, &signal()), Err(Risk::Quote));
    }
    for at in [BAR_MS - 1, 2 * BAR_MS] {
        assert_eq!(
            l.grid(&m, &a, Book { at, ..BOOK }, &signal()),
            Err(Risk::Stale)
        );
    }
    for (s, reason) in [
        (
            Signal {
                market: "@1035".into(),
                ..signal()
            },
            Risk::Stale,
        ),
        (
            Signal {
                close_ms: 0,
                ..signal()
            },
            Risk::Stale,
        ),
        (
            Signal {
                established: false,
                ..signal()
            },
            Risk::Protected,
        ),
    ] {
        assert_eq!(l.grid(&m, &a, BOOK, &s), Err(reason));
        assert_eq!(l.prepare_pair(&m, &a, BOOK, &s, Buy), Ok(None));
    }
    let rebuild = Signal {
        rebuild: true,
        ..signal()
    };
    assert_eq!(l.prepare_pair(&m, &a, BOOK, &rebuild, Sell), Ok(None));
    for side in [0, -1] {
        let s = Signal {
            close_ms: l.last_close() + BAR_MS,
            side,
            ..signal()
        };
        l.set_crash(side == 0);
        l.observe(&s, true, false).unwrap();
        let book = Book {
            at: s.close_ms,
            ..BOOK
        };
        assert_eq!(l.grid(&m, &a, book, &s), Err(Risk::Protected));
        assert_eq!(l.prepare_pair(&m, &a, book, &s, Sell), Ok(None));
    }
    assert_eq!(l.active().count(), 0);
}

#[test]
fn grid_filters_crosses_unprofitable_sales_and_prices_outside_limits() {
    let m = mainnet_fixture();
    let s = Signal {
        bids: [dec!(19), dec!(80), dec!(75), dec!(75)],
        asks: [dec!(181), dec!(79), dec!(81), dec!(83)],
        ..signal()
    };
    let mut l = ledger_with(
        Limits::simulation(),
        vec![Lot {
            cost: dec!(81),
            ..lot("high")
        }],
    );
    let rows = l.grid(&m, &l.simulated_account(), BOOK, &s).unwrap();
    assert_eq!(
        rows.iter().map(|d| d.price).collect::<Vec<_>>(),
        [dec!(75), dec!(83)]
    );
    let mut a = l.simulated_account();
    a.free_hype = dec!(0.12);
    assert!(
        l.grid(&m, &a, BOOK, &s)
            .unwrap()
            .iter()
            .all(|d| d.side == Buy)
    );
    for price in 70..74 {
        prepare(&mut l, due(Buy, D::from(price))).unwrap();
    }
    assert_eq!(prepare(&mut l, due(Buy, dec!(74))), Err(Risk::Quote));
    let rows = l.grid(&m, &l.simulated_account(), BOOK, &s).unwrap();
    assert_eq!(rows, [due(Sell, dec!(83))]);
}

#[test]
fn cancel_only_open_orders_on_the_affected_side_or_a_neutral_reset() {
    let mut l = ledger();
    for (side, price, oid, blocked) in [(Buy, dec!(75), 1, -1), (Sell, dec!(85), 2, 1)] {
        let id = open(&mut l, due(side, price), oid);
        let order = l.order(&id).unwrap();
        assert!(should_cancel(order, blocked, false, false));
        assert!(!should_cancel(order, -blocked, false, true));
        assert!(!should_cancel(order, 0, false, false));
        assert!(should_cancel(order, 0, false, true));
    }
    let id = l.order_by_oid(1).unwrap().id.clone();
    l.cancel(&id, 1).unwrap();
    assert!(!should_cancel(l.order(&id).unwrap(), -1, true, true));
}

#[test]
fn pair_obligations_survive_price_and_slot_rejections_then_settle_independently() {
    let m = mainnet_fixture();
    let mut l = ledger();
    assert_eq!(
        l.prepare_pair(&m, &l.simulated_account(), BOOK, &signal(), Buy),
        Ok(None)
    );
    for (side, price, oid) in [(Sell, dec!(85), 1), (Buy, dec!(75), 2)] {
        let id = open(&mut l, due(side, price), oid);
        assert_eq!(l.fill(&id, trade(oid, side, price)), Ok(true));
    }
    let s = Signal {
        close_ms: 2 * BAR_MS,
        ..signal()
    };
    let book = Book {
        at: s.close_ms,
        ..BOOK
    };
    l.observe(&s, true, false).unwrap();
    let before = l.clone();
    for (side, quote) in [
        (
            Buy,
            Book {
                bid: dec!(19),
                ..book
            },
        ),
        (
            Sell,
            Book {
                ask: dec!(181),
                ..book
            },
        ),
    ] {
        assert_eq!(
            l.prepare_pair(&m, &l.simulated_account(), quote, &s, side),
            Ok(None)
        );
    }
    let tiny_close = Signal {
        close: dec!(0.001),
        ..s.clone()
    };
    assert_eq!(
        l.prepare_pair(&m, &l.simulated_account(), book, &tiny_close, Buy),
        Ok(None)
    );
    assert_eq!(l, before);
    let mut ids = vec![];
    for price in [79, 78, 77, 76, 75] {
        let id = prepare(
            &mut l,
            Due {
                time: book.at,
                ..due(Buy, D::from(price))
            },
        )
        .unwrap();
        ids.push(id);
        if price == 79 || price == 75 {
            let old = l.clone();
            assert_eq!(
                l.prepare_pair(&m, &l.simulated_account(), book, &s, Buy),
                Ok(None)
            );
            assert_eq!(l, old);
        }
        if price == 79 {
            l.rejected(&ids.pop().unwrap()).unwrap();
        }
    }
    for id in ids {
        l.rejected(&id).unwrap();
    }
    for (side, expected) in [(Buy, dec!(79)), (Sell, dec!(81))] {
        let id = l
            .prepare_pair(&m, &l.simulated_account(), book, &s, side)
            .unwrap()
            .unwrap();
        let o = l.order(&id).unwrap();
        assert_eq!(
            (o.side, o.price, o.qty, o.purpose),
            (side, expected, ONE, Purpose::Pair)
        );
    }
    assert!(l.obligations().is_empty());
}

fn history(price: impl Fn(i64) -> D) -> Model {
    let mut model = Model::new("@107");
    for hour in 1..=169 {
        let close = price(hour);
        for start in [hour * HOUR_MS, hour * HOUR_MS + BAR_MS] {
            let bar = Candle {
                market: "@107".into(),
                interval: "30m".into(),
                start,
                end: start + BAR_MS - 1,
                open: close,
                high: close,
                low: close,
                close,
                volume: ONE,
                trades: 1,
            };
            model.push(bar, start + BAR_MS).unwrap();
        }
        if hour == 168 {
            assert_eq!(model.crash_reference(), Err(DataError::Warmup));
        }
    }
    model
}

#[test]
fn crash_distinguishes_three_hour_losses_from_a_weak_short_term_trend() {
    use Trigger::{CrashProtect, ExtremeDip};
    // Only the three-hour loss breaches the threshold in these two paths.
    for (last, mid, expected) in [(96, 95, CrashProtect), (91, 90, ExtremeDip)] {
        let r = history(|i| if i <= 167 { dec!(100) } else { D::from(last) })
            .crash_reference()
            .unwrap();
        let verdict = r.evaluate(D::from(mid), r.through).unwrap();
        assert!(verdict.drop_1h > verdict.crash_1h);
        assert_eq!(verdict.trigger, Some(expected));
    }
    // A long decline with a small final drop. A recent bounce lifts RSI above 33.
    for (last, expected) in [(dec!(90), Some(CrashProtect)), (dec!(91), None)] {
        let r = history(|i| match i {
            1..=155 => dec!(120),
            169 => last,
            _ => dec!(90),
        })
        .crash_reference()
        .unwrap();
        let verdict = r.evaluate(last - dec!(0.5), r.through).unwrap();
        assert!(verdict.drop_1h > verdict.crash_1h && verdict.drop_3h > verdict.crash_3h);
        assert_eq!(verdict.rsi < 33., expected.is_some());
        assert_eq!(verdict.trigger, expected);
    }
}

#[test]
fn circuit_rejects_misaligned_observations_and_can_trip_at_close() {
    let mut model = history(|_| dec!(100));
    let r = model.crash_reference().unwrap();
    let t = r.through;
    assert_eq!(r.evaluate(dec!(100), t + HOUR_MS), Err(DataError::Gap));
    assert_eq!(
        r.evaluate(dec!(97), t).unwrap().trigger,
        Some(Trigger::CrashProtect)
    );
    assert_eq!(r.evaluate(dec!(100), t - 1), Err(DataError::Gap));
    assert_eq!(r.evaluate(ZERO, t), Err(DataError::Price));
    assert_eq!(r.evaluate(dec!(99), t).unwrap().trigger, None);
    let mut c = Circuit::default();
    let end = t + HOUR_MS;
    assert_eq!(c.closed(&r, dec!(90), end - 1), Err(DataError::Gap));
    assert_eq!(c, Circuit::default());
    c.closed(&r, dec!(100), end).unwrap();
    assert_eq!(c.active, None);
    let mut c = Circuit::default();
    c.closed(&r, dec!(90), end).unwrap();
    assert_eq!(c.active, Some(Trigger::ExtremeDip));
    // Two intraday trips, each followed by a flat close. Only a full quiet hour counts.
    let mut c = Circuit::default();
    c.book(&r, dec!(90), t + 1, true).unwrap();
    for i in 0..3 {
        let prior = model.crash_reference().unwrap();
        let now = prior.through;
        if i == 1 {
            c.book(&prior, dec!(90), now + 1, true).unwrap();
            assert_eq!(c.book(&prior, dec!(100), now, true), Err(DataError::Time));
        }
        c.closed(&prior, dec!(100), now + HOUR_MS).unwrap();
        for start in [now, now + BAR_MS] {
            let bar = Candle {
                start,
                end: start + BAR_MS - 1,
                ..model.history().back().unwrap().clone()
            };
            model.push(bar, start + BAR_MS).unwrap();
        }
        let next = model.crash_reference().unwrap();
        c.book(&next, dec!(100), next.through, i != 2).unwrap();
        assert_eq!(c.active, Some(Trigger::ExtremeDip));
    }
    let next = model.crash_reference().unwrap();
    c.book(&next, dec!(100), next.through + 1, true).unwrap();
    assert_eq!(c.active, None);
}

#[test]
fn invalid_clocks_do_not_authorize_or_advance_recovery() {
    use AuthorityError::{Clock, InvalidBinding, InvalidPreview};
    let binding = |expires_ms| {
        Binding::new(
            Network::Testnet,
            "0x1111111111111111111111111111111111111111",
            "H1",
            b"fixture",
            Terms {
                expires_ms,
                cleanup_ms: 1000,
                allow_restart: false,
            },
        )
    };
    assert_eq!(binding(1000), Err(InvalidBinding));
    let b = binding(1001).unwrap();
    assert_eq!(Preview::new(b.clone(), -1).unwrap_err(), InvalidPreview);
    assert_eq!(Preview::new(b.clone(), 1001).unwrap_err(), InvalidPreview);
    let fresh = || Preview::new(b.clone(), 1).unwrap();
    assert_eq!(fresh().valid_until_ms(), 1001);
    assert_eq!(
        fresh().approve(&binding(1002).unwrap(), 1).unwrap_err(),
        InvalidPreview
    );
    for now in [0, 1001] {
        assert_eq!(fresh().approve(&b, now).unwrap_err(), InvalidPreview);
    }
    let mut grant = fresh().approve(&b, 1).unwrap();
    grant.reconciled();
    use grid_engine::authority::{Access, Block, Checks};
    let ok = Checks {
        exclusive: true,
        market_fresh: true,
        outcomes_known: true,
    };
    assert_eq!(grant.check(&b, 1, ok), Access::CancelOnly(Block::Cleanup));
    assert_eq!(grant.check(&b, 1001, ok), Access::ReadOnly(Block::Expired));
    let mut saved = serde_json::to_value(Preview::new(b.clone(), 0).unwrap()).unwrap();
    saved["created_ms"] = (-1).into();
    let preview: Preview = serde_json::from_value(saved).unwrap();
    assert_eq!(preview.approve(&b, 0).unwrap_err(), InvalidPreview);
    let mut nonce: Nonce = serde_json::from_str(r#"{"last_ms":-2,"last_nonce":42}"#).unwrap();
    assert_eq!(nonce.reserve(-1), Err(Clock));
    assert_eq!(nonce.reserve(0), Ok(43));
    assert_eq!(nonce.reserve(-1), Err(Clock));
    let mut ahead: Nonce = serde_json::from_str(r#"{"last_ms":0,"last_nonce":86400000}"#).unwrap();
    assert_eq!(ahead.reserve(1), Err(AuthorityError::Nonce));
    assert_eq!(ahead.reserve(2), Ok(86_400_001));
    assert_eq!(Backoff::unknown(-1).unwrap_err(), Clock);
    let mut valid = Backoff::unknown(0).unwrap();
    assert_eq!(valid.poll(-1), Err(Clock));
    assert_eq!(valid.poll(10_000), Ok(Probe::Query(1)));
    let mut invalid: Backoff = serde_json::from_str(r#"{"attempts":0,"next_ms":-1}"#).unwrap();
    assert_eq!(invalid.poll(0), Err(Clock));
    let mut exhausted: Backoff = serde_json::from_str(r#"{"attempts":5,"next_ms":12000}"#).unwrap();
    assert_eq!(exhausted.poll(11_999), Ok(Probe::WaitUntil(12_000)));
    assert_eq!(exhausted.poll(12_000), Ok(Probe::QueryAndAlert));
    assert_eq!(exhausted.poll(12_000), Ok(Probe::WaitUntil(612_000)));
}
