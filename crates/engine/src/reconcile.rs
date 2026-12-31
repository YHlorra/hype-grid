//! One account, one fixed inclusive fill window. No I/O or dispatch here.
use crate::{
    evidence::{OrderState, OrderStatus, VenueError},
    ledger::{Due, Fill, Ledger, MIN_ORDER, Phase, Purpose, Risk},
    market::Market,
};
use rust_decimal::Decimal as D;
use std::collections::BTreeMap;

/// Query every dispatched, active cloid and the overlapping fill window through
/// the same bound AccountClient. Preserve history errors, including missing anchors.
/// `market` is the query market, independently compared with the authorized one.
#[derive(Debug)]
pub struct Evidence {
    pub market: Market,
    pub start_ms: i64,
    pub end_ms: i64,
    pub statuses: Vec<OrderStatus>,
    pub fills: Result<Vec<Fill>, VenueError>,
}

#[derive(Debug)]
pub struct Reconciled {
    pub due: Vec<Due>,
    pub rejected_pause: bool,
}

/// On error retain the entire ledger and invalidate readiness. On success persist
/// the ledger, candidates and cursor together. An open cancellation stays pending.
/// Check the account snapshot, current targets, authority and risk before reuse.
pub fn reconcile(
    ledger: &mut Ledger,
    market: &Market,
    evidence: &Evidence,
) -> Result<Reconciled, Risk> {
    reconcile_known(ledger, market, evidence, &[])
}

// Only the two-observation recovery path can supply unresolved, unacknowledged
// members. Their original rows and full reservations remain in the projection.
pub(crate) fn reconcile_known(
    ledger: &mut Ledger,
    market: &Market,
    evidence: &Evidence,
    missing: &[String],
) -> Result<Reconciled, Risk> {
    if missing.iter().any(|id| {
        !ledger.order(id).is_some_and(|o| o.unacknowledged())
            || evidence
                .statuses
                .iter()
                .any(|s| s.order.cloid.as_ref() == Some(id))
    }) {
        return Err(Risk::Conflict);
    }
    if market != &evidence.market || market.sz_decimals != 2 || market.quantity(D::ONE).is_err() {
        return Err(Risk::Facts);
    }
    let fills = evidence.fills.as_ref().map_err(|_| Risk::Uncertain)?;
    let start = evidence.start_ms;
    let end = evidence.end_ms;
    let anchor = ledger
        .fills_from(i64::MIN)
        .next_back()
        .map(|f| f.time)
        .or_else(|| ledger.active().map(|o| o.created).min());
    if start <= 0 || end < start || anchor.is_some_and(|at| !(start..=end).contains(&at)) {
        return Err(Risk::Uncertain);
    }

    let mut next = ledger.clone();
    let mut by_oid = BTreeMap::new();
    for status in &evidence.statuses {
        let row = &status.order;
        let id = row.cloid.as_deref().ok_or(Risk::Ownership)?;
        let order = ledger.order(id).ok_or(Risk::Ownership)?;
        if order.id != id
            || row.oid == 0
            || order.oid.is_some_and(|oid| oid != row.oid)
            || row.side != order.side
            || row.price != order.price
            || row.qty != order.qty
        {
            return Err(Risk::Ownership);
        }
        if row.time < order.created || status.time < row.time || status.time > end {
            return Err(Risk::Stale);
        }
        if market.price(row.side, row.price) != Ok(row.price)
            || market.quantity(row.qty) != Ok(row.qty)
            || !(D::ZERO..=row.qty).contains(&row.remaining)
            || row.remaining.normalize().scale() > market.sz_decimals
            || by_oid.insert(row.oid, (id, status)).is_some()
        {
            return Err(Risk::Conflict);
        }
        let valid = match status.state {
            OrderState::Open => {
                row.remaining > D::ZERO
                    && !matches!(order.phase, Phase::Closed | Phase::Reconciling)
            }
            OrderState::Filled => row.remaining == D::ZERO,
            OrderState::Canceled => row.remaining > D::ZERO,
            OrderState::Rejected | OrderState::RejectedPause => {
                row.remaining == row.qty && matches!(order.phase, Phase::Unknown | Phase::Closed)
            }
        };
        if !valid || order.phase == Phase::Prepared {
            return Err(Risk::Conflict);
        }
        next.ack(id, row.oid)?;
    }
    if next
        .active()
        .any(|o| !missing.contains(&o.id) && !o.oid.is_some_and(|oid| by_oid.contains_key(&oid)))
    {
        return Err(Risk::Uncertain);
    }

    // Check every overlapping trade, including those for already closed orders.
    let mut rows = BTreeMap::new();
    for f in fills {
        if !(start..=end).contains(&f.time) {
            return Err(Risk::Stale);
        }
        if rows.insert((f.oid, f.tid), f).is_some_and(|old| old != f) {
            return Err(Risk::Conflict);
        }
    }
    for (&oid, (_, status)) in &by_oid {
        for old in ledger.order_fills(oid) {
            check_fill(market, status, old)?;
        }
    }
    for old in ledger.fills_from(start) {
        match rows.remove(&(old.oid, old.tid)) {
            Some(row) if row != old => return Err(Risk::Conflict),
            None => return Err(Risk::Uncertain),
            _ => (),
        }
    }
    let mut fresh: Vec<_> = rows.into_values().collect();
    fresh.sort_unstable_by_key(|f| (f.time, f.tid, f.oid));
    for f in fresh {
        if let Some(&(id, status)) = by_oid.get(&f.oid) {
            check_fill(market, status, f)?;
            next.fill(id, f.clone())?;
        } else if ledger.order_by_oid(f.oid).is_some() || ledger.order_fills(f.oid).next().is_some()
        {
            return Err(Risk::Conflict);
        }
        // Other account orders never establish ownership, even at the same price.
    }

    let mut due = Vec::new();
    for (oid, (id, status)) in by_oid {
        let row = &status.order;
        let cumulative = row.qty - row.remaining;
        if next.order(id).ok_or(Risk::Ownership)?.filled != cumulative {
            return Err(Risk::Uncertain);
        }
        if status.state == OrderState::Open {
            continue;
        }
        next.terminal(id, oid, cumulative)?;
        let original = ledger.order(id).ok_or(Risk::Ownership)?;
        if status.state == OrderState::Canceled
            && original.phase != Phase::Closed
            && matches!(
                original.quote_purpose(),
                crate::ledger::QuotePurpose::Classic(Purpose::Grid | Purpose::Remainder)
            )
            && cumulative > D::ZERO
            && row.price * row.remaining >= MIN_ORDER
        {
            due.push(Due {
                side: row.side,
                price: row.price,
                qty: row.remaining,
                time: status.time,
                purpose: Purpose::Remainder,
            });
        }
    }
    *ledger = next;
    Ok(Reconciled {
        due,
        rejected_pause: evidence
            .statuses
            .iter()
            .any(|s| s.state == OrderState::RejectedPause),
    })
}

fn check_fill(market: &Market, status: &OrderStatus, f: &Fill) -> Result<(), Risk> {
    let row = &status.order;
    // Open's statusTimestamp may predate partial fills. A terminal one cannot.
    if f.time < row.time
        || (status.state != OrderState::Open && f.time > status.time)
        || f.side != row.side
        || f.price != row.price
        || market.quantity(f.qty) != Ok(f.qty)
    {
        return Err(Risk::Fill);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        BAR_MS, WARMUP,
        candle::Candle,
        evidence::OpenOrder,
        ledger::{Limits, Token},
        market::{Side, mainnet_fixture},
        planner::Book,
        signal::Model,
    };
    use rust_decimal::dec;

    const T: i64 = (WARMUP as i64 + 2) * BAR_MS;

    fn setup(purpose: Purpose) -> (Ledger, String, Evidence) {
        let market = mainnet_fixture();
        let mut model = Model::new(&market.coin);
        for start in (BAR_MS..T).step_by(BAR_MS as usize) {
            model
                .push(
                    Candle {
                        market: market.coin.clone(),
                        interval: "30m".into(),
                        start,
                        end: start + BAR_MS - 1,
                        open: dec!(82),
                        high: dec!(83),
                        low: dec!(81),
                        close: dec!(82),
                        volume: D::ONE,
                        trades: 1,
                    },
                    start + BAR_MS,
                )
                .unwrap();
        }
        let mut ledger = Ledger::new("fixture".into(), Limits::simulation(), vec![]).unwrap();
        ledger
            .observe(model.signal().unwrap(), true, false)
            .unwrap();
        let status = submit(&mut ledger, 7, Side::Buy, dec!(80), purpose);
        let id = status.order.cloid.clone().unwrap();
        (
            ledger,
            id,
            Evidence {
                market,
                start_ms: T,
                end_ms: T + 10,
                statuses: vec![status],
                fills: Ok(vec![]),
            },
        )
    }

    fn submit(
        ledger: &mut Ledger,
        oid: u64,
        side: Side,
        price: D,
        purpose: Purpose,
    ) -> OrderStatus {
        let book = Book {
            bid: dec!(81),
            ask: dec!(83),
            at: T,
        };
        let qty = D::ONE;
        let id = ledger
            .prepare(
                &mainnet_fixture(),
                &ledger.simulated_account(),
                book.bounds(ledger),
                Due {
                    side,
                    price,
                    qty,
                    purpose,
                    time: T,
                },
            )
            .unwrap();
        ledger.dispatch(&id).unwrap();
        OrderStatus {
            order: OpenOrder {
                oid,
                cloid: Some(id),
                side,
                price,
                qty,
                remaining: qty,
                time: T + 1,
            },
            state: OrderState::Open,
            time: T + 1,
        }
    }

    fn trade(tid: u64, qty: D) -> Fill {
        Fill {
            oid: 7,
            tid,
            time: T + 2,
            side: Side::Buy,
            price: dec!(80),
            qty,
            fee: dec!(0.0001),
            token: Token::HYPE,
        }
    }

    fn finish(e: &mut Evidence, remaining: D) {
        let s = &mut e.statuses[0];
        s.order.remaining = remaining;
        s.state = if remaining == D::ZERO {
            OrderState::Filled
        } else {
            OrderState::Canceled
        };
        s.time = T + 4;
    }

    fn unchanged(l: &mut Ledger, evidence: &Evidence) {
        let before = l.clone();
        assert!(reconcile(l, &mainnet_fixture(), evidence).is_err());
        assert_eq!(*l, before);
    }

    #[test]
    fn lost_ack_replays_unsorted_overlap_once_and_ignores_manual_trade() {
        let (mut l, id, mut e) = setup(Purpose::Grid);
        finish(&mut e, D::ZERO);
        let a = trade(1, dec!(0.25));
        let b = Fill {
            token: Token::USDC,
            fee: dec!(-0.01),
            ..trade(2, dec!(0.75))
        };
        let manual = Fill {
            oid: 8,
            ..a.clone()
        };
        e.fills = Ok(vec![b, a.clone(), manual, a]);
        assert!(
            reconcile(&mut l, &mainnet_fixture(), &e)
                .unwrap()
                .due
                .is_empty()
        );
        let o = l.order(&id).unwrap();
        assert_eq!((o.phase, o.oid, o.filled), (Phase::Closed, Some(7), D::ONE));
        assert_eq!((l.cash(), l.hype()), (dec!(400.01), dec!(1.9999)));
        assert_eq!(
            (l.fills().count(), l.lots().len(), l.obligations().len()),
            (2, 2, 2)
        );
        assert_eq!(l.obligations()[0].qty, dec!(0.2499));
        let before = l.clone();
        e.fills.as_mut().unwrap().reverse();
        assert!(
            reconcile(&mut l, &mainnet_fixture(), &e)
                .unwrap()
                .due
                .is_empty()
        );
        assert_eq!(l, before);
        e.statuses.clear();
        e.fills.as_mut().unwrap()[0].fee = D::ZERO;
        unchanged(&mut l, &e);
    }

    #[test]
    fn checkpoint_indexes_preserve_overlap_and_earlier_partial_checks() {
        let (mut ledger, id, mut e) = setup(Purpose::Grid);
        let older = trade(9, dec!(0.2));
        let anchor = Fill {
            time: T + 3,
            ..trade(2, dec!(0.3))
        };
        let peer = Fill {
            time: T + 3,
            ..trade(1, dec!(0.1))
        };
        e.statuses[0].order.remaining = dec!(0.4);
        e.fills = Ok(vec![anchor.clone(), older.clone(), peer.clone()]);
        reconcile(&mut ledger, &mainnet_fixture(), &e).unwrap();
        let encoded = serde_json::to_vec(&ledger).unwrap();
        let mut copy: Ledger = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(copy, ledger);
        assert_eq!(serde_json::to_vec(&copy).unwrap(), encoded);
        assert_eq!(copy.active().count(), 1);
        assert_eq!(copy.order_by_oid(7), copy.order(&id));
        assert_eq!(copy.fills_from(T + 3).count(), 2);
        e.start_ms = T + 3;
        e.fills = Ok(vec![anchor.clone()]);
        unchanged(&mut copy, &e);
        e.fills = Ok(vec![anchor, peer]);
        reconcile(&mut copy, &mainnet_fixture(), &e).unwrap();
        assert_eq!(copy, ledger);
        // Although outside the window, the first partial still constrains
        // the status time. Changing its timestamp on replay is also invalid.
        e.statuses[0].order.time = T + 3;
        e.statuses[0].time = T + 3;
        unchanged(&mut copy, &e);
        e.statuses[0].order.time = T + 1;
        e.fills.as_mut().unwrap().push(Fill {
            time: T + 3,
            ..older
        });
        unchanged(&mut copy, &e);
        copy.terminal(&id, 7, dec!(0.6)).unwrap();
        assert_eq!(copy.active().count(), 0);
        assert!(copy.order_by_oid(7).is_some());
        assert_eq!(ledger.active().count(), 1);
        let mut bad = serde_json::to_value(&ledger).unwrap();
        bad["orders"][&id]["id"] = serde_json::json!("mismatch");
        assert!(serde_json::from_value::<Ledger>(bad).is_err());
    }

    #[test]
    fn restart_rejects_ambiguous_order_and_fill_keys() {
        let (mut l, id, mut e) = setup(Purpose::Grid);
        finish(&mut e, D::ZERO);
        e.fills = Ok(vec![trade(1, D::ONE)]);
        reconcile(&mut l, &mainnet_fixture(), &e).unwrap();
        let mut checkpoint = serde_json::to_value(&l).unwrap();
        let mut duplicate = checkpoint["orders"][&id].clone();
        duplicate["id"] = serde_json::json!("duplicate");
        checkpoint["orders"]["duplicate"] = duplicate;
        assert!(serde_json::from_value::<Ledger>(checkpoint).is_err());
        let mut checkpoint = serde_json::to_value(&l).unwrap();
        checkpoint["fills"]["7:1"]["tid"] = serde_json::json!(2);
        assert!(serde_json::from_value::<Ledger>(checkpoint).is_err());
    }

    #[test]
    fn cancel_in_flight_books_partials_then_releases_only_confirmed_remainder_once() {
        let (mut l, id, mut e) = setup(Purpose::Grid);
        l.ack(&id, 7).unwrap();
        l.cancel(&id, 7).unwrap();
        e.statuses[0].order.remaining = dec!(0.7);
        e.fills = Ok(vec![trade(1, dec!(0.3))]);
        assert!(
            reconcile(&mut l, &mainnet_fixture(), &e)
                .unwrap()
                .due
                .is_empty()
        );
        assert_eq!(l.order(&id).unwrap().phase, Phase::Cancelling);
        assert_eq!(
            l.available(&l.simulated_account()).unwrap().locked_cash,
            dec!(56.0224)
        );
        finish(&mut e, dec!(0.5));
        unchanged(&mut l, &e);
        e.fills = Ok(vec![trade(2, dec!(0.2))]);
        unchanged(&mut l, &e);
        e.fills.as_mut().unwrap().push(trade(1, dec!(0.3)));
        e.start_ms = T + 2;
        let due = reconcile(&mut l, &mainnet_fixture(), &e).unwrap().due;
        assert_eq!(
            due,
            vec![Due {
                side: Side::Buy,
                price: dec!(80),
                qty: dec!(0.5),
                time: T + 4,
                purpose: Purpose::Remainder
            }]
        );
        assert_eq!(l.active().count(), 0);
        assert_eq!(
            l.available(&l.simulated_account()).unwrap().locked_cash,
            D::ZERO
        );
        assert_eq!(l.obligations().len(), 2);
        assert!(
            reconcile(&mut l, &mainnet_fixture(), &e)
                .unwrap()
                .due
                .is_empty()
        );
    }

    #[test]
    fn unknown_gap_or_late_conflict_rolls_back_the_whole_batch() {
        let (mut l, id, mut e) = setup(Purpose::Grid);
        l.ack(&id, 7).unwrap();
        let mut other = submit(&mut l, 8, Side::Buy, dec!(79), Purpose::Grid);
        finish(&mut e, D::ZERO);
        e.fills = Ok(vec![trade(1, D::ONE)]);
        unchanged(&mut l, &e);
        other.order.remaining = dec!(0.5);
        e.statuses.push(other);
        unchanged(&mut l, &e);
        e.fills = Err(VenueError::Gap);
        unchanged(&mut l, &e);
        let second = Fill {
            oid: 8,
            price: dec!(79),
            ..trade(2, dec!(0.5))
        };
        e.fills = Ok(vec![trade(1, D::ONE), second]);
        e.statuses.reverse();
        reconcile(&mut l, &mainnet_fixture(), &e).unwrap();
        assert_eq!(l.fills().count(), 2);
        assert_eq!(l.active().next().unwrap().remaining(), dec!(0.5));
        e.start_ms = T + 3;
        unchanged(&mut l, &e);
    }

    #[test]
    fn mismatched_identity_amount_and_time_never_release_a_reservation() {
        let (mut l, id, mut e) = setup(Purpose::Grid);
        l.ack(&id, 7).unwrap();
        finish(&mut e, D::ZERO);
        e.fills = Ok(vec![trade(1, D::ONE)]);
        let original = e.statuses[0].order.clone();
        for mutate in [
            (|r: &mut OpenOrder| r.cloid = None) as fn(&mut OpenOrder),
            |r| r.cloid = Some("manual".into()),
            |r| r.oid = 8,
            |r| r.side = Side::Sell,
            |r| r.price += D::ONE,
            |r| r.qty += D::ONE,
            |r| r.remaining = dec!(0.01),
            |r| r.time = T - 1,
            |r| r.time = T + 3,
        ] {
            mutate(&mut e.statuses[0].order);
            unchanged(&mut l, &e);
            e.statuses[0].order = original.clone();
        }
        for mutate in [
            (|f: &mut Fill| f.oid = 8) as fn(&mut Fill),
            |f| f.side = Side::Sell,
            |f| f.time = T,
            |f| f.time = T + 5,
            |f| f.price -= D::ONE,
            |f| f.qty = dec!(0.9),
            |f| f.qty = dec!(1.01),
            |f| f.tid = 0,
        ] {
            let mut f = trade(1, D::ONE);
            mutate(&mut f);
            e.fills = Ok(vec![f]);
            unchanged(&mut l, &e);
        }
        e.fills = Ok(vec![trade(1, D::ONE)]);
        e.statuses[0].time = e.end_ms + 1;
        unchanged(&mut l, &e);
        e.statuses[0].time = T + 4;
        e.market.asset += 1;
        unchanged(&mut l, &e);
    }

    #[test]
    fn no_replacement_for_pairs_dust_or_unfilled_cancellations() {
        for (purpose, qty) in [
            (Purpose::Pair, dec!(0.5)),
            (Purpose::Grid, dec!(0.9)),
            (Purpose::Grid, D::ZERO),
        ] {
            let (mut l, id, mut e) = setup(purpose);
            finish(&mut e, D::ONE - qty);
            if qty > D::ZERO {
                e.fills = Ok(vec![trade(1, qty)]);
            }
            assert!(
                reconcile(&mut l, &mainnet_fixture(), &e)
                    .unwrap()
                    .due
                    .is_empty()
            );
            assert_eq!(l.order(&id).unwrap().phase, Phase::Closed);
        }
    }

    #[test]
    fn sell_fills_during_cancel_reconcile_after_restart_without_double_spending_lots() {
        let (mut l, _, mut e) = setup(Purpose::Grid);
        finish(&mut e, D::ZERO);
        let buy = Fill {
            fee: D::ZERO,
            ..trade(1, D::ONE)
        };
        e.fills = Ok(vec![buy]);
        reconcile(&mut l, &mainnet_fixture(), &e).unwrap();
        let mut sell = submit(&mut l, 8, Side::Sell, dec!(85), Purpose::Grid);
        let id = sell.order.cloid.clone().unwrap();
        l.ack(&id, 8).unwrap();
        l.cancel(&id, 8).unwrap();
        l.terminal(&id, 8, D::ONE).unwrap();
        let mut l: Ledger = serde_json::from_slice(&serde_json::to_vec(&l).unwrap()).unwrap();
        assert_eq!(l.order(&id).unwrap().phase, Phase::Reconciling);
        sell.order.time = T + 5;
        sell.time = T + 5;
        e.statuses = vec![sell];
        unchanged(&mut l, &e);
        finish(&mut e, D::ZERO);
        e.statuses[0].time = T + 8;
        let sell_fill = Fill {
            oid: 8,
            tid: 2,
            time: T + 8,
            side: Side::Sell,
            price: dec!(85),
            qty: D::ONE,
            fee: dec!(0.034),
            token: Token::USDC,
        };
        e.fills.as_mut().unwrap().push(sell_fill);
        assert!(
            reconcile(&mut l, &mainnet_fixture(), &e)
                .unwrap()
                .due
                .is_empty()
        );
        assert_eq!(l.cash(), dec!(484.966));
        assert_eq!(l.hype(), l.limits().base);
        assert!(l.lots().is_empty());
        assert_eq!(l.order(&id).unwrap().phase, Phase::Closed);
        let before = l.clone();
        reconcile(&mut l, &mainnet_fixture(), &e).unwrap();
        assert_eq!(l, before);
    }

    #[test]
    fn rejection_requires_unknown_submission_without_fills() {
        for state in [OrderState::Rejected, OrderState::RejectedPause] {
            let (mut l, id, mut e) = setup(Purpose::Grid);
            e.statuses[0].state = state;
            e.fills = Ok(vec![trade(1, dec!(0.5))]);
            unchanged(&mut l, &e);
            e.fills = Ok(vec![]);
            let mut acknowledged = l.clone();
            acknowledged.ack(&id, 7).unwrap();
            unchanged(&mut acknowledged, &e);
            let result = reconcile(&mut l, &mainnet_fixture(), &e).unwrap();
            assert!(result.due.is_empty());
            assert_eq!(result.rejected_pause, state == OrderState::RejectedPause);
            assert_eq!(l.order(&id).unwrap().phase, Phase::Closed);
            assert_eq!(l.cash(), l.limits().cash);
        }
    }
}
