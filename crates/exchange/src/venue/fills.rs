use super::*;
use grid_engine::ledger::{Fill, Token};
use std::collections::{BTreeMap, BTreeSet};

/// Decode one maker fill from REST or WS. Never infer the fee currency from side.
pub fn parse_fill(market: &Market, row: &Value) -> Result<Fill> {
    if row["coin"] != market.coin {
        return Err(VenueError::Market);
    }
    match row["crossed"].as_bool() {
        Some(false) => (),
        Some(true) => return Err(VenueError::Crossed),
        None => return Err(Data),
    }
    let token = match row["feeToken"].as_str() {
        Some("USDC") => Token::USDC,
        Some("HYPE") => Token::HYPE,
        _ => return Err(Data),
    };
    let price = positive(&row["px"])?;
    let qty = positive(&row["sz"])?;
    let fee = decimal(&row["fee"])?;
    let units = match token {
        Token::USDC => price.checked_mul(qty).ok_or(Data)?,
        Token::HYPE => qty,
    };
    if qty.normalize().scale() > market.sz_decimals || fee.abs() >= units {
        return Err(Data);
    }
    Ok(Fill {
        oid: id(&row["oid"])?,
        tid: id(&row["tid"])?,
        time: time(&row["time"])?,
        side: side(&row["side"])?,
        price,
        qty,
        fee,
        token,
    })
}

/// Full pages are evidence, but only a non-saturated subwindow can confirm them.
#[derive(Default)]
struct History<'a> {
    seen: BTreeSet<(i64, String, u64, u64)>,
    confirmed: BTreeSet<(i64, String, u64, u64)>,
    fills: BTreeMap<(i64, u64, u64), Fill>,
    owned: Option<&'a (dyn Fn(u64) -> bool + Sync)>,
}
impl History<'_> {
    fn page(&mut self, market: &Market, start: i64, end: i64, v: &Value) -> Result<Option<i64>> {
        let rows = v.as_array().ok_or(Data)?;
        let full = rows.len() >= 500;
        if rows.len() > 2000 || (full && start == end) {
            return Err(Gap);
        }
        let mut times = Vec::with_capacity(rows.len());
        for row in rows {
            let at = time(&row["time"])?;
            if !(start..=end).contains(&at) {
                return Err(Gap);
            }
            times.push(at);
            let coin = row["coin"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 128)
                .ok_or(Data)?;
            let (tid, oid) = (id(&row["tid"])?, id(&row["oid"])?);
            let key = (at, coin.to_owned(), tid, oid);
            self.seen.insert(key.clone());
            if self.seen.len() >= 10_000 {
                return Err(Gap);
            }
            if !full {
                self.confirmed.insert(key);
            }
            if coin == market.coin && self.owned.is_none_or(|accept| accept(oid)) {
                let f = parse_fill(market, row)?;
                let prev = self
                    .fills
                    .entry((at, tid, oid))
                    .or_insert_with(|| f.clone());
                if prev != &f {
                    return Err(Data);
                }
            }
        }
        if !full {
            return Ok(None);
        }
        times.sort_unstable();
        let median = times[times.len() / 2];
        Ok(Some(if median > start && median < end {
            median
        } else {
            start + (end - start) / 2
        }))
    }
    fn finish(self, anchor: Option<&Fill>) -> Result<Vec<Fill>> {
        if self.seen.is_empty()
            || self.seen != self.confirmed
            || anchor.is_some_and(|f| self.fills.get(&(f.time, f.tid, f.oid)) != Some(f))
        {
            return Err(Gap);
        }
        Ok(self.fills.into_values().collect())
    }
}

impl AccountClient<'_> {
    /// Start and end are inclusive. Replays the saved fill too. A first query without
    /// an anchor still requires independent reconciliation of balances and orders.
    pub async fn fills(
        &self,
        start_ms: i64,
        end_ms: i64,
        anchor: Option<&Fill>,
    ) -> Result<Vec<Fill>> {
        self.scoped_fills(start_ms, end_ms, anchor, None).await
    }
    /// Page through the entire account. Only enforce maker and fee semantics
    /// on known strategy order IDs, including closed orders with zero fills.
    pub async fn scoped_fills(
        &self,
        start_ms: i64,
        end_ms: i64,
        anchor: Option<&Fill>,
        owned: Option<BTreeSet<u64>>,
    ) -> Result<Vec<Fill>> {
        self.filtered_fills(start_ms, end_ms, anchor, |oid| {
            owned.as_ref().is_none_or(|ids| ids.contains(&oid))
        })
        .await
    }
    /// Membership can be checked against the ledger index without copying
    /// the full set of historical order IDs on each page or audit.
    pub async fn filtered_fills(
        &self,
        start_ms: i64,
        end_ms: i64,
        anchor: Option<&Fill>,
        owned: impl Fn(u64) -> bool + Sync,
    ) -> Result<Vec<Fill>> {
        if start_ms <= 0
            || end_ms < start_ms
            || anchor.is_some_and(|f| f.time <= 0 || f.time > end_ms)
        {
            return Err(Gap);
        }
        let start = anchor.map_or(start_ms, |f| f.time.min(start_ms));
        let mut history = History {
            owned: Some(&owned),
            ..History::default()
        };
        let mut windows = vec![(start, end_ms)];
        while let Some((lo, hi)) = windows.pop() {
            let page = self.venue.info(json!({"type":"userFillsByTime","user":self.user,"startTime":lo,"endTime":hi,"aggregateByTime":false})).await?;
            if let Some(mid) = history.page(self.market, lo, hi, &page)? {
                // Preserve the shared millisecond unless the window has only two ticks.
                windows.push((if mid == lo { lo + 1 } else { mid }, hi));
                windows.push((lo, mid));
            }
        }
        history.finish(anchor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use grid_engine::market::mainnet_fixture;
    fn row(t: i64) -> Value {
        json!({"coin":"@107","time":t,"tid":t,"oid":7,"crossed":false,"side":"B","px":"80","sz":"0.15","fee":"-0.0001","feeToken":"USDC","builderFee":"0.00002"})
    }
    #[test]
    fn actual_signed_fee_and_conflicts() {
        let m = mainnet_fixture();
        let mut r = row(1);
        let f = parse_fill(&m, &r).unwrap();
        assert_eq!((f.token, f.fee), (Token::USDC, dec!(-0.0001)));
        let mut h = History::default();
        h.page(&m, 1, 1, &json!([r])).unwrap();
        r["feeToken"] = json!("HYPE");
        assert_eq!(parse_fill(&m, &r).unwrap().token, Token::HYPE);
        assert_eq!(h.page(&m, 1, 1, &json!([r])), Err(Data));
        r["feeToken"] = json!("BTC");
        assert_eq!(parse_fill(&m, &r), Err(Data));
        r["crossed"] = json!(true);
        assert_eq!(parse_fill(&m, &r), Err(VenueError::Crossed));
    }
    #[test]
    fn external_taker_is_counted_for_pagination_but_not_maker_accounting() {
        let mut manual = row(2);
        manual["crossed"] = json!(true);
        manual["oid"] = json!(8);
        let mut h = History {
            owned: Some(&|oid| oid == 7),
            ..History::default()
        };
        let m = mainnet_fixture();
        h.page(&m, 1, 2, &json!([row(1), manual])).unwrap();
        assert_eq!(h.confirmed.len(), 2);
        assert_eq!(
            h.finish(None).unwrap(),
            vec![parse_fill(&m, &row(1)).unwrap()]
        );
    }
    #[test]
    fn full_account_cap_overlap_and_lost_rows() {
        let m = mainnet_fixture();
        let mut rows: Vec<_> = (1..=500).map(row).collect();
        rows[0]["coin"] = json!("BTC");
        let mut h = History::default();
        assert_eq!(h.page(&m, 1, 500, &json!(rows)).unwrap(), Some(251));
        h.page(&m, 1, 251, &json!(&rows[..251])).unwrap();
        h.page(&m, 251, 500, &json!(&rows[250..])).unwrap();
        let anchor = parse_fill(&m, &rows[1]).unwrap();
        assert_eq!(h.finish(Some(&anchor)).unwrap().len(), 499);
        let mut h = History::default();
        h.page(&m, 1, 500, &json!(rows)).unwrap();
        h.page(&m, 1, 251, &json!(&rows[..251])).unwrap();
        assert_eq!(h.finish(Some(&anchor)), Err(Gap));
    }
    #[test]
    fn saturated_tick_empty_and_missing_anchor_are_gaps() {
        let m = mainnet_fixture();
        let mut h = History::default();
        assert_eq!(h.page(&m, 1, 1, &Value::Array(vec![row(1); 500])), Err(Gap));
        h.page(&m, 1, 2, &json!([])).unwrap();
        assert_eq!(h.finish(None), Err(Gap));
        let mut h = History::default();
        h.page(&m, 1, 2, &json!([row(2)])).unwrap();
        assert_eq!(h.finish(Some(&parse_fill(&m, &row(1)).unwrap())), Err(Gap));
    }
}
