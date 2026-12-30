//! Read-only repair of missing order lookups. No transport error or malformed
//! response is ever treated as a negative observation.
use super::*;
use crate::hex_id;
use crate::ledger::{Ledger, Order};

impl AccountClient<'_> {
    /// Recover the venue record by its other identifiers. Never assign an
    /// unrelated account order on the basis of price, size or side.
    pub async fn resolve_order(&self, order: &Order) -> Result<OrderStatus> {
        let key = OrderId::Cloid(&order.id);
        match self.order_status(key).await {
            Err(VenueError::MissingOrder) => (),
            result => return result,
        }
        if let Some(oid) = order.oid {
            match self.order_status(OrderId::Oid(oid)).await {
                Err(VenueError::MissingOrder) => (),
                result => return bind(order, result?),
            }
        }
        let history = self.query("historicalOrders").await?;
        match resolve_history(self.market, order, &history) {
            Err(VenueError::MissingOrder) if order.unacknowledged() => (),
            result => return result,
        }
        // Some live orders are visible in the book before history catches up.
        // Require exact cloid attribution and obtain a full status by OID.
        let open = self.query("frontendOpenOrders").await?;
        let oid = open_identity(order, &open)?;
        bind(order, self.order_status(OrderId::Oid(oid)).await?)
    }

    /// This independent check must see all market fills, including unknown
    /// exchange IDs that are deliberately skipped by normal incremental audits.
    pub async fn check_absence(&self, ledger: &Ledger, order: &Order) -> Result<()> {
        let missing = async {
            match self.order_status(OrderId::Cloid(&order.id)).await {
                Err(VenueError::MissingOrder) => Ok(()),
                Err(e) => Err(e),
                Ok(_) => Err(VenueError::UnknownOrder),
            }
        };
        let ((), history, fills, open) = tokio::try_join!(
            missing,
            self.query("historicalOrders"),
            self.query("userFills"),
            self.query("openOrders"),
        )?;
        check_absence(self.market, ledger, order, &history, &fills, &open)
    }
}

fn open_identity(local: &Order, open: &Value) -> Result<u64> {
    let mut found = None;
    for row in open.as_array().ok_or(Data)? {
        if row["cloid"]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case(&local.id))
            && found.replace(id(&row["oid"])?).is_some()
        {
            return Err(Data);
        }
    }
    found.ok_or(VenueError::MissingOrder)
}

fn bind(local: &Order, mut status: OrderStatus) -> Result<OrderStatus> {
    let row = &mut status.order;
    if local.oid.is_some_and(|oid| oid != row.oid)
        || row.cloid.as_ref().is_some_and(|id| id != &local.id)
        || (row.cloid.is_none() && local.oid != Some(row.oid))
    {
        return Err(VenueError::UnknownOrder);
    }
    row.cloid = Some(local.id.clone());
    Ok(status)
}

fn resolve_history(m: &Market, order: &Order, history: &Value) -> Result<OrderStatus> {
    let mut found = None;
    for item in history.as_array().ok_or(Data)? {
        let row = &item["order"];
        let oid = id(&row["oid"])?;
        if Some(oid) == order.oid
            || row["cloid"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case(&order.id))
        {
            if found.is_some() {
                return Err(Data);
            }
            let status = account::parse_status(
                m,
                OrderId::Oid(oid),
                &json!({"status":"order","order":item}),
            )?;
            found = Some(bind(order, status)?);
        }
    }
    found.ok_or(VenueError::MissingOrder)
}

fn check_absence(
    m: &Market,
    ledger: &Ledger,
    order: &Order,
    history: &Value,
    fills: &Value,
    open: &Value,
) -> Result<()> {
    if !order.unacknowledged() {
        return Err(VenueError::UnknownOrder);
    }
    for row in open.as_array().ok_or(Data)? {
        if coin(row)? == m.coin {
            return Err(VenueError::UnknownOrder);
        }
    }
    let rows = history.as_array().ok_or(Data)?;
    let mut earliest = i64::MAX;
    let mut overlap = false;
    for item in rows {
        let row = &item["order"];
        let oid = id(&row["oid"])?;
        let at = time(&row["timestamp"])?;
        let updated = time(&item["statusTimestamp"])?;
        if updated < at || item["status"].as_str().is_none_or(str::is_empty) {
            return Err(Data);
        }
        earliest = earliest.min(updated);
        if !row["cloid"].is_null() {
            let cloid = row["cloid"]
                .as_str()
                .filter(|s| hex_id(s, 32))
                .ok_or(Data)?;
            if cloid.eq_ignore_ascii_case(&order.id) {
                return Err(VenueError::UnknownOrder);
            }
        }
        if coin(row)? == m.coin {
            // A venue may omit cloid. An unexplained contemporaneous record
            // cannot be waved away as a manual order.
            if at >= order.created && ledger.order_by_oid(oid).is_none() {
                return Err(VenueError::UnknownOrder);
            }
            overlap |= at < order.created && ledger.order_by_oid(oid).is_some();
        }
    }
    if rows.len() > 2000
        || (rows.len() == 2000 && earliest >= order.created)
        || (ledger.known_oids().next().is_some() && !overlap)
    {
        return Err(Gap);
    }
    let rows = fills.as_array().ok_or(Data)?;
    let anchor = ledger.fills_from(i64::MIN).next_back();
    let mut anchored = anchor.is_none();
    let mut earliest = i64::MAX;
    for row in rows {
        let at = time(&row["time"])?;
        earliest = earliest.min(at);
        if coin(row)? == m.coin {
            let oid = id(&row["oid"])?;
            if at >= order.created && ledger.order_by_oid(oid).is_none() {
                return Err(VenueError::UnknownOrder);
            }
            if let Some(f) = anchor
                && f.oid == oid
                && f.tid == id(&row["tid"])?
            {
                if parse_fill(m, row)? != *f {
                    return Err(Data);
                }
                anchored = true;
            }
        }
    }
    if !anchored || rows.len() > 2000 || (rows.len() == 2000 && earliest >= order.created) {
        return Err(Gap);
    }
    Ok(())
}

fn coin(row: &Value) -> Result<&str> {
    row["coin"].as_str().filter(|s| !s.is_empty()).ok_or(Data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ledger::Limits, market::mainnet_fixture};
    fn sample() -> Order {
        serde_json::from_value(json!({
            "id":"0x11111111111111111111111111111111","oid":null,"side":"buy",
            "price":"80","qty":"2","filled":"0","phase":"Unknown","purpose":"Grid",
            "created":1000,"lots":[],"terminal":null
        }))
        .unwrap()
    }

    fn row() -> Value {
        json!({"status":"filled","statusTimestamp":1001,"order":{
            "coin":"@107","oid":7,"tif":"Alo","timestamp":1000,"limitPx":"80",
            "side":"B","origSz":"2","sz":"0","isTrigger":false,"reduceOnly":false,
            "orderType":"Limit","cloid":sample().id}})
    }

    #[test]
    fn history_can_recover_a_lost_receipt_only_by_identity() {
        let m = mainnet_fixture();
        let mut o = sample();
        let found = resolve_history(&m, &o, &json!([row()])).unwrap();
        assert_eq!(found.order.oid, 7);
        assert_eq!(found.state, OrderState::Filled);
        assert!(resolve_history(&m, &o, &json!([row(), row()])).is_err());
        assert_eq!(open_identity(&o, &json!([row()["order"]])), Ok(7));
        assert!(open_identity(&o, &json!([row()["order"], row()["order"]])).is_err());
        let mut other = row();
        other["order"]["cloid"] = Value::Null;
        assert_eq!(
            open_identity(&o, &json!([other["order"]])),
            Err(VenueError::MissingOrder)
        );
        assert_eq!(
            resolve_history(&m, &o, &json!([other])),
            Err(VenueError::MissingOrder)
        );
        o.oid = Some(7);
        assert_eq!(resolve_history(&m, &o, &json!([other])).unwrap(), found);
        other["order"]["cloid"] = json!("0x22222222222222222222222222222222");
        assert!(resolve_history(&m, &o, &json!([other])).is_err());
    }

    #[test]
    fn never_ignore_unattributed_fills_orders_truncation_or_malformed_pages() {
        let m = mainnet_fixture();
        let l = Ledger::new("fixture".into(), Limits::simulation(), vec![]).unwrap();
        let mut o = sample();
        let empty = json!([]);
        let check = |h: &Value, f: &Value, b: &Value| check_absence(&m, &l, &o, h, f, b);
        assert!(check(&empty, &empty, &empty).is_ok());
        assert!(check(&json!([row()]), &empty, &empty).is_err());
        let mut other = row();
        other["order"]["cloid"] = Value::Null;
        assert!(check(&json!([other]), &empty, &empty).is_err());
        assert!(
            check(
                &empty,
                &json!([{"coin":"@107","oid":100,"time":1000}]),
                &empty
            )
            .is_err()
        );
        assert!(check(&empty, &empty, &json!([{"coin":"@107"}])).is_err());
        assert!(check(&json!([{}]), &empty, &empty).is_err());
        assert!(check(&empty, &Value::Null, &empty).is_err());
        let full = Value::Array(vec![json!({"coin":"ETH","time":1000}); 2000]);
        assert_eq!(check(&empty, &full, &empty), Err(Gap));
        o.oid = Some(7);
        assert!(check_absence(&m, &l, &o, &empty, &empty, &empty).is_err());
    }
}
