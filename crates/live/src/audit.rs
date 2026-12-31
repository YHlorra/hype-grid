use super::*;
use grid_engine::{execution::CheckedAudit, reconcile::Evidence};
use grid_exchange::venue::{OrderStatus, VenueError};

pub(super) struct Proof {
    pub evidence: Evidence,
    pub checked: CheckedAudit,
    pub snapshot: Snapshot,
    pub capacity: Option<std::result::Result<u64, VenueError>>,
    pub observed: i64,
}

fn window(
    ledger: &Ledger,
    statuses: &[OrderStatus],
    start: i64,
    anchor: Option<i64>,
) -> (i64, bool) {
    let from = anchor
        .or_else(|| ledger.active().map(|o| o.created).min())
        .unwrap_or(start);
    // Until the first fill, zero cumulative execution on EVERY active order
    // can be checked without interpreting an empty history page as proof.
    (
        from,
        anchor.is_some() || statuses.iter().any(|s| s.order.qty != s.order.remaining),
    )
}

pub(super) async fn collect(
    client: &AccountClient<'_>,
    m: &Market,
    clock: &Clock,
    ledger: Ledger,
    start: i64,
    deadlines: std::collections::BTreeMap<String, i64>,
    may_place: bool,
) -> Result<Proof> {
    let observed = clock.bounds_ms()?.0;
    let orders = ledger.active().collect::<Vec<_>>();
    let statuses = client.resolve_orders(orders).await?;
    let end = clock.bounds_ms()?.0;
    let anchor = ledger.fills_from(i64::MIN).next_back();
    let (from, need) = window(&ledger, &statuses, start, anchor.map(|f| f.time));
    // The fill window is already closed. Check account mode while fetching
    // the overlap, but read balances and resting orders only after replay.
    let history = async {
        if !need {
            return Ok(Vec::new());
        }

        client
            .filtered_fills(from, end, anchor, |oid| {
                ledger.order_by_oid(oid).is_some() || statuses.iter().any(|s| s.order.oid == oid)
            })
            .await
    };
    let (account, fills) = tokio::try_join!(biased; client.begin_snapshot(), history)?;
    let evidence = Evidence {
        market: m.clone(),
        start_ms: from,
        end_ms: end,
        statuses,
        fills: Ok(fills),
    };
    let checked = CheckedAudit::new(ledger, m, &evidence, deadlines, observed)?;
    // A settled, unchanged range needs no address-action allowance to read
    // its book. A fill or terminal transition can create work during the audit.
    let capacity = async {
        if may_place || checked.inventory_changed() {
            Some(client.request_capacity().await)
        } else {
            None
        }
    };
    // A failed allowance lookup blocks new orders only. It must not discard
    // confirmed fills, stop cancellation, or invalidate a sound account read.
    let (snapshot, capacity) = tokio::join!(account.finish(checked.ledger()), capacity);
    let mut snapshot = snapshot?;
    // frontendOpenOrders may omit cloid. Attach it only via the separate
    // orderStatus query whose asset, oid, side, size and price were reconciled.
    for row in &mut snapshot.open {
        if let Some(s) = evidence.statuses.iter().find(|s| s.order.oid == row.oid) {
            if s.order.time != row.time
                || s.order.remaining != row.remaining
                || s.order.price != row.price
                || s.order.side != row.side
                || s.order.qty != row.qty
            {
                return Err(VenueError::UnknownOrder.into());
            }
            row.cloid.clone_from(&s.order.cloid);
        }
    }
    if clock.bounds_ms()?.1 - observed > 10_000 {
        return Err(VenueError::Clock.into());
    }
    Ok(Proof {
        evidence,
        checked,
        snapshot,
        capacity,
        observed,
    })
}
