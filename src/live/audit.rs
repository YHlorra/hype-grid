use super::*;
use futures_util::{StreamExt, TryStreamExt, stream};
use hype_grid::{
    reconcile::{Evidence, reconcile},
    venue::{OrderId, OrderStatus, VenueError},
};

pub(super) struct Proof {
    pub evidence: Evidence,
    pub snapshot: Snapshot,
    pub capacity: u64,
    pub observed: i64,
}

fn window(ledger: &Ledger, statuses: &[OrderStatus], start: i64) -> (i64, bool) {
    let anchor = ledger.fills().map(|f| f.time).max();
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
    mut ledger: Ledger,
    start: i64,
    deadlines: std::collections::BTreeMap<String, i64>,
) -> Result<Proof> {
    let observed = clock.bounds_ms()?.0;
    let ids = ledger.active().map(|o| o.id.clone()).collect::<Vec<_>>();
    let statuses: Vec<_> = stream::iter(ids)
        .map(|id| async move { client.order_status(OrderId::Cloid(&id)).await })
        .buffer_unordered(4)
        .try_collect()
        .await?;
    let end = clock.bounds_ms()?.0;
    let (from, need) = window(&ledger, &statuses, start);
    let anchor = ledger.fills().max_by_key(|f| f.time).cloned();
    let fills = if need {
        let owned = ledger
            .known_oids()
            .chain(statuses.iter().map(|s| s.order.oid))
            .collect();
        client
            .scoped_fills(from, end, anchor.as_ref(), Some(owned))
            .await?
    } else {
        vec![]
    };
    let evidence = Evidence {
        market: m.clone(),
        start_ms: from,
        end_ms: end,
        statuses,
        fills: Ok(fills),
    };
    reconcile(&mut ledger, m, &evidence)?;
    Session::reopen_expired(&mut ledger, &deadlines, &evidence, observed)?;
    let (mut snapshot, capacity) =
        tokio::try_join!(client.snapshot(&ledger), client.request_capacity())?;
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
        snapshot,
        capacity,
        observed,
    })
}
