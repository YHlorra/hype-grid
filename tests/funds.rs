//! Synthetic exchange evidence only. Exercise the public ledger and planner.
use hype_grid::{
    BAR_MS,
    ledger::{Account, Due, Fill, Ledger, Limits, Lot, Order, Phase, Purpose, Risk, Token},
    market::{
        Side::{self, Buy, Sell},
        mainnet_fixture,
    },
    planner::{Book, should_cancel},
    signal::{Reason, Signal, Stage},
};
use rust_decimal::{Decimal as D, dec};
use std::collections::HashSet;

const SEED: u64 = 0x4859_5045_2026_1228;
const UNIT: i64 = 10_000_000_000;
const CENT: i64 = UNIT / 100;

// SplitMix64. Each case starts at SEED + case, independent of execution order.
struct Rng(u64);
impl Rng {
    fn pick(&mut self, n: i64) -> i64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let x = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        let x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((x ^ (x >> 31)) % n as u64) as i64
    }
}

fn units(n: i64) -> D {
    D::new(n, 10)
}

// Independent integer journal. All cash and asset amounts use 10^-10 units.
// Manual holds are 20 USDC (0.25 HYPE bid) and 0.20 HYPE on every snapshot.
struct Journal {
    cash: i64,
    hype: i64,
    bids: i64,
    asks: i64,
    principal: i64,
    trades: usize,
}

impl Journal {
    fn reserve(&mut self, side: Side, milli_price: i64, cents: i64) {
        match side {
            Buy => {
                self.bids += cents * CENT;
                self.principal += cents * milli_price * (CENT / 1000);
            }
            Sell => self.asks += cents * CENT,
        }
    }

    fn check(&self, l: &Ledger, seed: u64) {
        let locked = self.principal + self.principal / 2500;
        let free = self.cash - 140 * UNIT - locked;
        let sale = self.hype - 120 * CENT - self.asks;
        let room = 1575 * CENT - self.hype - self.bids;
        assert!(free >= 0 && sale >= 0 && room >= 0, "seed={seed:#x}");
        assert_eq!(
            (l.cash(), l.hype()),
            (units(self.cash), units(self.hype)),
            "seed={seed:#x}"
        );
        assert_eq!(l.fills().count(), self.trades, "seed={seed:#x}");
        assert_eq!(l.obligations().len(), self.trades, "seed={seed:#x}");
        let account = Account {
            total_cash: units(self.cash),
            total_hype: units(self.hype),
            free_cash: units(self.cash - 20 * UNIT),
            free_hype: units(self.hype - 20 * CENT),
            manual_buys: dec!(0.25),
            manual_sells: dec!(0.20),
            manual_cost: dec!(20),
            reported: vec![],
        };
        let a = l
            .available(&account)
            .unwrap_or_else(|e| panic!("seed={seed:#x}: {e}"));
        assert_eq!(
            (a.cash, a.hype, a.room, a.gap),
            (units(free), units(sale), units(room), D::ZERO),
            "seed={seed:#x}"
        );
        assert_eq!(
            (a.locked_cash, a.locked_hype),
            (units(locked), units(self.asks)),
            "seed={seed:#x}"
        );
    }
}

#[test]
fn ten_thousand_distinct_exchange_histories() {
    let mut seen = HashSet::new();
    for seed in SEED..SEED + 10_000 {
        let mut rng = Rng(seed);
        let mut l = ledger();
        let mut j = Journal {
            cash: 480 * UNIT,
            hype: 3 * UNIT,
            bids: 0,
            asks: 0,
            principal: 0,
            trades: 0,
        };
        let mut open = vec![];
        let mut history = vec![];
        for (i, (side, min_px)) in [(Buy, 75_000), (Sell, 84_000), (Buy, 78_000), (Sell, 87_000)]
            .into_iter()
            .enumerate()
        {
            let px = min_px + rng.pick(3000);
            let size = 15 + rng.pick(76);
            let id = prepare(&mut l, side, D::new(px, 3), D::new(size, 2)).unwrap();
            j.reserve(side, px, size);
            j.check(&l, seed);
            l.dispatch(&id).unwrap();
            assert_eq!(l.dispatch(&id), Err(Risk::Uncertain), "seed={seed:#x}");
            assert_eq!(
                prepare(&mut l, side, D::new(px, 3), D::new(size, 2)),
                Err(Risk::Uncertain),
                "seed={seed:#x}"
            );
            j.check(&l, seed);
            let oid = i as u64 + 1;
            l.ack(&id, oid).unwrap();
            open.push((id, oid, side, px, size));
        }
        while !open.is_empty() {
            let (id, oid, side, px, size) = open.swap_remove(rng.pick(open.len() as i64) as usize);
            let executed = if rng.pick(3) == 0 {
                size
            } else {
                2 + rng.pick(size - 2)
            };
            let split = 1 + rng.pick(executed - 1);
            let cancel_at = rng.pick(2);
            let terminal_at = cancel_at + rng.pick(3 - cancel_at);
            let times = [rng.pick(3), rng.pick(3)];
            let mut filled = 0;
            for index in 0..=2 {
                if index == cancel_at {
                    l.cancel(&id, oid).unwrap();
                    assert_eq!(l.order(&id).unwrap().phase, Phase::Cancelling);
                    j.check(&l, seed);
                }
                if index == terminal_at {
                    l.terminal(&id, oid, D::new(executed, 2)).unwrap();
                    if filled < executed {
                        assert_eq!(l.order(&id).unwrap().phase, Phase::Reconciling);
                    } else {
                        j.reserve(side, px, executed - size);
                    }
                    j.check(&l, seed);
                }
                if index == 2 {
                    break;
                }
                let qty = if index == 0 { split } else { executed - split };
                let rate = [-1, 0, 10, 40][rng.pick(4) as usize];
                let in_base = side == Buy && rng.pick(2) == 0;
                let gross = qty * px * (CENT / 1000);
                let fee = (if in_base { qty * CENT } else { gross }) / 100_000 * rate;
                let time = times[index as usize];
                history.push((
                    side,
                    px,
                    size,
                    qty,
                    time,
                    rate,
                    in_base,
                    cancel_at,
                    terminal_at,
                ));
                let f = Fill {
                    oid,
                    tid: 2 - index as u64,
                    time: BAR_MS + time,
                    side,
                    price: D::new(px, 3),
                    qty: D::new(qty, 2),
                    fee: units(fee),
                    token: if in_base { Token::HYPE } else { Token::USDC },
                };
                assert_eq!(l.fill(&id, f.clone()), Ok(true), "seed={seed:#x}");
                assert_eq!(l.fill(&id, f), Ok(false), "seed={seed:#x}");
                let sign = if side == Buy { 1 } else { -1 };
                j.cash -= sign * gross + if in_base { 0 } else { fee };
                j.hype += sign * qty * CENT - if in_base { fee } else { 0 };
                j.trades += 1;
                j.reserve(side, px, -qty);
                filled += qty;
                if filled == executed && index >= terminal_at {
                    j.reserve(side, px, executed - size);
                }
                j.check(&l, seed);
            }
            assert_eq!(l.order(&id).unwrap().phase, Phase::Closed, "seed={seed:#x}");
        }
        assert_eq!(l.active().count(), 0);
        assert!(
            seen.insert(history),
            "duplicate economic events, seed={seed:#x}"
        );
    }
    assert_eq!(seen.len(), 10_000);
}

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
        stage: Stage::Open,
        reason: Reason::None,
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

fn book(at: i64) -> Book {
    Book {
        bid: dec!(81.99),
        ask: dec!(82.01),
        at,
    }
}

fn ledger() -> Ledger {
    let lot = Lot {
        source: "opening".into(),
        time: 1,
        qty: dec!(2),
        cost: dec!(120),
    };
    let mut l = Ledger::new("offline:funds".into(), Limits::simulation(), vec![lot]).unwrap();
    assert_eq!(l.observe(&signal(1), true, false), Ok(true));
    l
}

fn prepare(l: &mut Ledger, side: Side, price: D, qty: D) -> Result<String, Risk> {
    let time = l.last_close();
    l.prepare(
        &mainnet_fixture(),
        &l.simulated_account(),
        book(time).bounds(l),
        Due {
            side,
            price,
            qty,
            time,
            purpose: Purpose::Grid,
        },
    )
}

fn dip(l: &mut Ledger, reason: Reason) -> Signal {
    let bar = l.last_close() / BAR_MS;
    let down = Signal {
        side: -1,
        stage: Stage::Confirmed,
        reason: Reason::Hour,
        ..signal(bar + 1)
    };
    assert_eq!(l.observe(&down, true, false), Ok(true));
    Signal {
        reason,
        rebuild: true,
        dip_release: true,
        ..signal(bar + 2)
    }
}

fn buy(oid: u64, qty: D, time: i64) -> Fill {
    Fill {
        oid,
        tid: 1,
        time,
        side: Buy,
        price: dec!(81),
        qty,
        fee: qty * dec!(0.0004),
        token: Token::HYPE,
    }
}

fn open_order(l: &mut Ledger, side: Side, price: D, qty: D, oid: u64) -> String {
    let id = prepare(l, side, price, qty).unwrap();
    l.dispatch(&id).unwrap();
    l.ack(&id, oid).unwrap();
    id
}

#[test]
fn crash_consumes_release_once_and_only_targets_owned_bids() {
    for reason in [Reason::Range, Reason::Reclaim] {
        let mut l = ledger();
        let bid = open_order(&mut l, Buy, dec!(80), D::ONE, 7);
        let ask = open_order(&mut l, Sell, dec!(84), D::ONE, 8);
        let release = dip(&mut l, reason);
        assert_eq!(l.observe(&release, true, true), Ok(true));
        assert!(l.halted() && !l.released());
        assert_eq!(l.reserve(), dec!(120));
        assert_eq!(prepare(&mut l, Buy, dec!(79), D::ONE), Err(Risk::Protected));
        assert!(should_cancel(l.order(&bid).unwrap(), 0, true, true));
        assert!(!should_cancel(l.order(&ask).unwrap(), 0, true, true));
        assert_eq!(l.cancel(&bid, 77), Err(Risk::Ownership));
        assert_eq!(l.cancel("manual", 7), Err(Risk::Ownership));
        l.cancel(&bid, 7).unwrap();
        let funds = l.available(&l.simulated_account()).unwrap();
        assert_eq!(
            (funds.locked_cash, funds.locked_hype),
            (dec!(80.032), D::ONE)
        );
        l.set_crash(false);
        assert_eq!(l.observe(&release, true, false), Ok(false));
        assert!(!l.released());
        assert_eq!(prepare(&mut l, Buy, dec!(79), D::ONE), Err(Risk::Uncertain));
        l.terminal(&bid, 7, D::ZERO).unwrap();
        let stale = dip(&mut l, reason);
        assert_eq!(l.observe(&stale, false, false), Ok(true));
        assert_eq!(l.observe(&stale, true, false), Ok(false));
        assert_eq!(l.reserve(), dec!(120));
        assert_eq!(l.active().count(), 1);
        assert_eq!(l.order(&ask).unwrap().phase, Phase::Open);
    }
}

#[test]
fn spent_reserve_becomes_a_gap_even_when_external_cash_arrives() {
    let mut l = ledger();
    let release = dip(&mut l, Reason::Range);
    assert_eq!(l.observe(&release, true, false), Ok(true));
    assert!(l.released());
    let id = open_order(&mut l, Buy, dec!(81), dec!(5), 9);
    l.set_crash(true);
    l.cancel(&id, 9).unwrap();
    assert_eq!(
        l.available(&l.simulated_account()).unwrap().gap,
        dec!(45.162)
    );
    assert_eq!(l.fill(&id, buy(9, dec!(5), release.close_ms + 1)), Ok(true));
    l.terminal(&id, 9, dec!(5)).unwrap();
    l.set_crash(false);
    assert_eq!(l.observe(&release, true, false), Ok(false));
    let mut a = l.simulated_account();
    a.total_cash += dec!(1000);
    a.free_cash += dec!(1000);
    let funds = l.available(&a).unwrap();
    assert_eq!((l.cash(), l.hype()), (dec!(75), dec!(7.998)));
    assert_eq!(
        (funds.gap, funds.locked_cash, funds.cash),
        (dec!(45), D::ZERO, D::ZERO)
    );
    let grid = l
        .grid(&mainnet_fixture(), &a, book(release.close_ms), &release)
        .unwrap();
    assert!(!grid.is_empty() && grid.iter().all(|d| d.side == Sell));
    assert_eq!(prepare(&mut l, Buy, dec!(81), dec!(0.13)), Err(Risk::Funds));
}

#[test]
fn timeout_restart_then_late_trade_and_cancel_require_consistent_evidence() {
    let mut l = ledger();
    let id = prepare(&mut l, Buy, dec!(81), D::ONE).unwrap();
    l.dispatch(&id).unwrap();
    let late = buy(7, dec!(0.4), BAR_MS + 1);
    let saved = serde_json::to_vec(&l).unwrap();
    let mut l: Ledger = serde_json::from_slice(&saved).unwrap();
    let old = l.clone();
    assert_eq!(l.fill(&id, late.clone()), Err(Risk::Ownership));
    assert_eq!(l.dispatch(&id), Err(Risk::Uncertain));
    assert_eq!(prepare(&mut l, Buy, dec!(81), D::ONE), Err(Risk::Uncertain));
    assert_eq!(
        l.grid(
            &mainnet_fixture(),
            &l.simulated_account(),
            book(BAR_MS),
            &signal(1)
        ),
        Err(Risk::Uncertain)
    );
    assert_eq!(l, old);
    l.ack(&id, 7).unwrap();
    l.cancel(&id, 7).unwrap();
    l.terminal(&id, 7, dec!(0.4)).unwrap();
    l.ack(&id, 7).unwrap();
    assert_eq!(l.order(&id).unwrap().phase, Phase::Reconciling);
    let mut disappeared = l.simulated_account();
    disappeared.reported.clear();
    disappeared.free_cash = disappeared.total_cash;
    assert_eq!(
        l.available(&disappeared).unwrap().locked_cash,
        dec!(81.0324)
    );
    let before = l.clone();
    assert_eq!(l.terminal(&id, 7, D::ZERO), Err(Risk::Conflict));
    assert_eq!(l.rejected(&id), Err(Risk::Conflict));
    assert_eq!(l.fill(&id, buy(7, dec!(0.41), BAR_MS + 1)), Err(Risk::Fill));
    assert_eq!(
        l.fill(
            &id,
            Fill {
                fee: dec!(0.4),
                ..late.clone()
            }
        ),
        Err(Risk::Fill)
    );
    assert_eq!(l.dispatch(&id), Err(Risk::Uncertain));
    assert_eq!(
        prepare(&mut l, Buy, dec!(81), dec!(0.6)),
        Err(Risk::Uncertain)
    );
    assert_eq!(l, before);
    assert_eq!(l.fill(&id, late.clone()), Ok(true));
    let settled = l.clone();
    assert_eq!(l.fill(&id, late.clone()), Ok(false));
    assert_eq!(
        l.fill(
            &id,
            Fill {
                fee: D::ZERO,
                ..late
            }
        ),
        Err(Risk::Conflict)
    );
    assert_eq!(l, settled);
    assert_eq!((l.cash(), l.hype()), (dec!(447.6), dec!(3.39984)));
    assert_eq!(l.active().count(), 0);
    assert_eq!(
        l.available(&l.simulated_account()).unwrap().locked_cash,
        D::ZERO
    );
    assert_eq!(l.obligations()[0].qty, dec!(0.39984));
    let next = prepare(&mut l, Buy, dec!(81), dec!(0.6)).unwrap();
    assert_ne!(id, next);
    assert_eq!(l.active().count(), 1);
}

#[test]
fn same_millisecond_lots_wait_then_combine_without_borrowing_dust() {
    let m = mainnet_fixture();
    let mut l = Ledger::new("offline:dust".into(), Limits::simulation(), vec![]).unwrap();
    l.observe(&signal(1), true, false).unwrap();
    assert_eq!(
        prepare(&mut l, Sell, dec!(84), dec!(0.13)),
        Err(Risk::Funds)
    );
    let close = 2 * BAR_MS;
    for (oid, at) in [(3, close), (1, close - 1), (2, close)] {
        let id = open_order(&mut l, Buy, dec!(81), dec!(0.13), oid);
        assert_eq!(l.fill(&id, buy(oid, dec!(0.13), at)), Ok(true));
    }
    let sources: Vec<_> = l.lots().iter().map(|lot| lot.source.as_str()).collect();
    assert_eq!(sources, ["fill:1:1", "fill:2:1", "fill:3:1"]);
    for lot in l.lots() {
        assert_eq!((lot.qty, lot.cost), (dec!(0.129948), dec!(10.53)));
    }
    l.observe(&signal(2), true, false).unwrap();
    let before = l.clone();
    assert_eq!(
        l.prepare_pair(&m, &l.simulated_account(), book(close), &signal(2), Sell),
        Ok(None)
    );
    assert_eq!(l, before);
    l.observe(&signal(3), true, false).unwrap();
    let id = l
        .prepare_pair(
            &m,
            &l.simulated_account(),
            book(3 * BAR_MS),
            &signal(3),
            Sell,
        )
        .unwrap()
        .unwrap();
    let order = l.order(&id).unwrap();
    assert_eq!((order.qty, order.price), (dec!(0.38), dec!(82.01)));
    assert_eq!(order.lots.len(), 3);
    assert_eq!(order.lots.iter().map(|a| a.qty).sum::<D>(), dec!(0.38));
    assert_eq!(l.obligations().len(), 1);
    assert_eq!(l.obligations()[0].qty, dec!(0.009844));
    assert_eq!(
        l.available(&l.simulated_account()).unwrap().hype,
        dec!(0.009844)
    );
    l.dispatch(&id).unwrap();
    l.ack(&id, 4).unwrap();
    let fill = Fill {
        oid: 4,
        tid: 1,
        side: Sell,
        price: dec!(82.01),
        time: 3 * BAR_MS + 1,
        qty: dec!(0.38),
        token: Token::USDC,
        fee: dec!(0.01246552),
    };
    assert_eq!(l.fill(&id, fill), Ok(true));
    assert_eq!((l.cash(), l.hype()), (dec!(479.56133448), dec!(1.009844)));
    assert_eq!(l.lots().len(), 1);
    assert_eq!(l.lots()[0].source, "fill:3:1");
    let reset = Signal {
        rebuild: true,
        ..signal(4)
    };
    let lots = l.lots().to_vec();
    l.observe(&reset, true, false).unwrap();
    assert!(l.obligations().is_empty());
    assert_eq!(l.lots(), lots);
}

#[test]
fn reported_and_missing_orders_consume_shared_funds_exactly_once() {
    let mut l = ledger();
    open_order(&mut l, Buy, dec!(80), D::ONE, 1);
    open_order(&mut l, Sell, dec!(84), dec!(0.5), 2);
    let mut a = Account {
        total_cash: dec!(480),
        total_hype: dec!(3),
        manual_cost: dec!(40),
        manual_buys: dec!(0.5),
        manual_sells: dec!(0.6),
        free_cash: dec!(360),
        free_hype: dec!(1.9),
        reported: vec![1, 2],
    };
    let known = l.available(&a).unwrap();
    assert_eq!(
        (known.cash, known.hype, known.room),
        (dec!(239.968), dec!(0.9), dec!(11.5))
    );
    a.reported.clear();
    a.free_cash += dec!(80);
    a.free_hype += dec!(0.5);
    assert_eq!(l.available(&a), Ok(known));
    a.total_cash += dec!(900);
    a.free_cash += dec!(900);
    a.total_hype += dec!(11.3);
    a.free_hype += dec!(11.3);
    let extra = l.available(&a).unwrap();
    assert_eq!(
        (extra.cash, extra.hype, extra.room),
        (dec!(279.968), dec!(1.5), dec!(0.2))
    );
    let m = mainnet_fixture();
    let b = book(BAR_MS);
    let rows = l.grid(&m, &a, b, &signal(1)).unwrap();
    let buys: Vec<_> = rows.iter().filter(|d| d.side == Buy).collect();
    assert_eq!(buys.len(), 1);
    assert_eq!((buys[0].price, buys[0].qty), (dec!(81), dec!(0.2)));
    assert_eq!(
        rows.iter()
            .filter(|d| d.side == Sell)
            .map(|d| d.qty)
            .sum::<D>(),
        dec!(1.5)
    );
    for d in rows {
        assert!(d.price * d.qty >= dec!(10.50));
        l.prepare(&m, &a, b.bounds(&l), d).unwrap();
    }
    let full = l.available(&a).unwrap();
    assert_eq!(
        (full.hype, full.room, full.locked_hype),
        (D::ZERO, D::ZERO, dec!(2))
    );
    assert_eq!(full.locked_cash, dec!(96.23848));
    a.manual_buys += dec!(0.01);
    a.manual_cost += dec!(0.8);
    assert_eq!(l.available(&a), Err(Risk::Funds));
}

#[test]
fn partial_sale_cannot_cross_a_more_expensive_lot_below_its_floor() {
    let lots = vec![
        Lot {
            time: 1,
            source: "first".into(),
            qty: dec!(0.2),
            cost: dec!(10),
        },
        Lot {
            time: 2,
            source: "second".into(),
            qty: dec!(0.3),
            cost: dec!(25.2),
        },
    ];
    let mut l = Ledger::new("offline:cost".into(), Limits::simulation(), lots).unwrap();
    l.observe(&signal(1), true, false).unwrap();
    let before = l.clone();
    // 84 * 1.01 / 0.9996 lies strictly between these adjacent prices.
    assert_eq!(
        prepare(&mut l, Sell, dec!(84.873), dec!(0.3)),
        Err(Risk::Cost)
    );
    assert_eq!(l, before);
    let id = open_order(&mut l, Sell, dec!(84.874), dec!(0.3), 1);
    let fill = Fill {
        oid: 1,
        tid: 1,
        time: BAR_MS,
        side: Sell,
        price: dec!(84.874),
        qty: dec!(0.25),
        token: Token::USDC,
        fee: dec!(-0.0002),
    };
    assert_eq!(l.fill(&id, fill), Ok(true));
    assert_eq!(l.cash(), dec!(501.2187));
    assert_eq!(l.lots().len(), 1);
    assert_eq!((l.lots()[0].qty, l.lots()[0].cost), (dec!(0.25), dec!(21)));
    assert_eq!(l.order(&id).unwrap().lots[0].qty, dec!(0.05));
    let a = l.available(&l.simulated_account()).unwrap();
    assert_eq!((a.hype, a.locked_hype), (dec!(0.20), dec!(0.05)));
}

#[test]
fn queued_buy_cannot_spend_reinstated_reserve() {
    let mut l = ledger();
    let release = dip(&mut l, Reason::Reclaim);
    assert_eq!(l.observe(&release, true, false), Ok(true));
    let id = prepare(&mut l, Buy, dec!(80), dec!(5)).unwrap();
    let reset = Signal {
        rebuild: true,
        ..signal(4)
    };
    assert_eq!(l.observe(&reset, true, false), Ok(true));
    assert_eq!(l.reserve(), dec!(120));
    assert!(
        l.dispatch(&id).is_err(),
        "stale buy would consume 40.16 USDC of reserve"
    );
    assert_ne!(l.order(&id).unwrap().phase, Phase::Unknown);
}

#[test]
fn reserve_support_is_one_minimum_bid_only_when_no_regular_bid_fits() {
    let m = mainnet_fixture();
    let b = book(BAR_MS);
    let s = Signal {
        bids: [dec!(81.9), dec!(81), dec!(80.9), dec!(80.8)],
        ..signal(1)
    };
    let mut l = Ledger::new_live("offline:support".into(), Limits::simulation(), vec![]).unwrap();
    l.observe(&s, true, false).unwrap();
    let mut a = l.simulated_account();
    // Only the last price can fit without dipping into the reserve.
    a.free_cash = dec!(131.32);
    let regular = l.grid(&m, &a, b, &s).unwrap();
    assert_eq!(regular.len(), 1);
    assert_eq!(
        (regular[0].price, regular[0].purpose),
        (dec!(80.8), Purpose::Grid)
    );
    a.free_cash = dec!(75);
    let rows = l.grid(&m, &a, b, &s).unwrap();
    assert_eq!(rows.len(), 1);
    let support = &rows[0];
    assert_eq!(
        (support.price, support.qty, support.purpose),
        (dec!(81), dec!(0.14), Purpose::Support)
    );
    assert_eq!(l.reserve(), dec!(120));
    assert_eq!(l.available(&a).unwrap().gap, dec!(45));
    for bad in [
        Due {
            purpose: Purpose::Grid,
            ..*support
        },
        Due {
            purpose: Purpose::Pair,
            ..*support
        },
        Due {
            qty: dec!(0.15),
            ..*support
        },
        Due {
            price: s.bids[0],
            ..*support
        },
    ] {
        assert_eq!(l.prepare(&m, &a, b.bounds(&l), bad), Err(Risk::Funds));
    }
    let id = l.prepare(&m, &a, b.bounds(&l), support.clone()).unwrap();
    assert!(l.grid(&m, &a, b, &s).unwrap().is_empty());
    let mut restored: Ledger = serde_json::from_slice(&serde_json::to_vec(&l).unwrap()).unwrap();
    assert_eq!(restored.dispatch_checked(&id, &a), Err(Risk::Funds));
    let cost = support.qty * support.price * (D::ONE + l.limits().fee);
    a.free_cash = cost - dec!(0.000001);
    assert_eq!(l.dispatch_checked(&id, &a), Err(Risk::Funds));
    a.free_cash = cost;
    l.dispatch_checked(&id, &a).unwrap();
    l.ack(&id, 1).unwrap();
    assert!(
        l.grid(&m, &l.simulated_account(), b, &s)
            .unwrap()
            .iter()
            .all(|d| d.purpose == Purpose::Grid)
    );
    a.free_cash = dec!(75);
    assert!(l.grid(&m, &a, b, &s).unwrap().is_empty());
    l.set_crash(true);
    assert!(should_cancel(l.order(&id).unwrap(), 0, true, false));
    assert_eq!(l.grid(&m, &a, b, &s), Err(Risk::Protected));
}

#[test]
fn support_exception_is_transient_and_cleared_on_every_close() {
    fn round_trip(order: &Order) -> Order {
        serde_json::from_slice(&serde_json::to_vec(order).unwrap()).unwrap()
    }

    let m = mainnet_fixture();
    let b = book(BAR_MS);
    let mut l = ledger();
    let mut a = l.simulated_account();
    a.free_cash = dec!(75);
    let bid = l.grid(&m, &a, b, &signal(1)).unwrap().remove(0);
    assert_eq!((bid.side, bid.purpose), (Buy, Purpose::Support));
    let qty = bid.qty;
    let id = l.prepare(&m, &a, b.bounds(&l), bid).unwrap();
    l.dispatch_checked(&id, &a).unwrap();
    let mut rejected = l.clone();
    rejected.rejected(&id).unwrap();

    l.ack(&id, 7).unwrap();
    let open = l.order(&id).unwrap();
    let funds = l.available(&a).unwrap();
    assert!(l.buy_funded(open, &funds));
    assert!(!l.buy_funded(&round_trip(open), &funds));

    let mut canceled = l.clone();
    canceled.terminal(&id, 7, D::ZERO).unwrap();
    let mut partial = l.clone();
    partial.terminal(&id, 7, dec!(0.01)).unwrap();
    partial.fill(&id, buy(7, dec!(0.01), BAR_MS + 1)).unwrap();
    l.fill(&id, buy(7, qty, BAR_MS + 1)).unwrap();
    for closed in [rejected, canceled, partial, l] {
        let order = closed.order(&id).unwrap();
        assert_eq!(order.phase, Phase::Closed);
        assert_eq!(&round_trip(order), order);
    }
}

#[test]
fn support_falls_back_only_with_real_cash_room_and_a_fresh_neutral_signal() {
    let m = mainnet_fixture();
    let s = Signal {
        bids: [dec!(81.9), dec!(81.8), dec!(81.7), dec!(81.6)],
        ..signal(1)
    };
    let b = book(BAR_MS);
    let mut l = Ledger::new("offline:fallback".into(), Limits::simulation(), vec![]).unwrap();
    let mut a = l.simulated_account();
    a.free_cash = dec!(11);
    l.observe(&s, true, false).unwrap();
    assert!(l.grid(&m, &a, b, &s).unwrap().is_empty());
    a.free_cash = dec!(120);
    a.total_hype = dec!(15.87);
    assert!(l.grid(&m, &a, b, &s).unwrap().is_empty());
    a.total_hype = D::ONE;
    let rows = l.grid(&m, &a, b, &s).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].price, rows[0].qty), (s.bids[0], dec!(0.14)));
    let id = l.prepare(&m, &a, b.bounds(&l), rows[0].clone()).unwrap();
    l.set_crash(true);
    assert_eq!(l.dispatch_checked(&id, &a), Err(Risk::Protected));
    l.set_crash(false);
    assert_eq!(l.dispatch_checked(&id, &a), Err(Risk::Funds));
    l.rejected(&id).unwrap();
    assert!(l.grid(&m, &a, b, &s).unwrap().is_empty());
    l.observe(&signal(2), false, false).unwrap();
    assert!(
        l.grid(&m, &a, book(2 * BAR_MS), &signal(2))
            .unwrap()
            .is_empty()
    );
    l.observe(&signal(3), true, false).unwrap();
    assert_eq!(
        l.grid(&m, &a, book(3 * BAR_MS), &signal(3)).unwrap().len(),
        1
    );
    let down = Signal {
        side: -1,
        ..signal(4)
    };
    l.observe(&down, true, false).unwrap();
    assert_eq!(
        l.grid(&m, &a, book(4 * BAR_MS), &down),
        Err(Risk::Protected)
    );
}

#[test]
fn base_fee_on_sell_uses_available_inventory_above_protected_base() {
    let mut l = ledger();
    let id = prepare(&mut l, Sell, dec!(84), D::ONE).unwrap();
    l.dispatch(&id).unwrap();
    l.ack(&id, 1).unwrap();
    let fill = Fill {
        oid: 1,
        tid: 1,
        side: Sell,
        price: dec!(84),
        time: BAR_MS + 1,
        qty: D::ONE,
        token: Token::HYPE,
        fee: dec!(0.0004),
    };
    assert_eq!(l.fill(&id, fill), Ok(true));
    assert_eq!((l.hype(), l.cash()), (dec!(1.9996), dec!(564)));
    assert_eq!(
        (l.lots()[0].qty, l.lots()[0].cost),
        (dec!(0.9996), dec!(59.976))
    );
    assert_eq!(l.active().count(), 0);
}
