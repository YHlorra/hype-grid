use super::*;
use crate::ledger::{Account, Ledger, Phase};
use std::collections::HashSet;

/// Bound to the actual trading account, never the agent wallet.
pub struct AccountClient<'a> {
    pub(super) venue: &'a Venue,
    pub(super) market: &'a Market,
    pub(super) user: &'a str,
    // Scheduling hint only. The post-signature request always reads mode again.
    mode_hint: std::sync::atomic::AtomicU8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fees {
    pub maker: D,
    pub taker: D,
    pub referral_discount: D,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenOrder {
    pub oid: u64,
    pub cloid: Option<String>,
    pub side: Side,
    pub price: D,
    pub qty: D,
    pub remaining: D,
    pub time: i64,
}

#[derive(Debug)]
pub struct Snapshot {
    pub account: Account,
    pub fees: Fees,
    pub open: Vec<OpenOrder>,
}

#[derive(Clone, Copy)]
pub enum OrderId<'a> {
    Oid(u64),
    Cloid(&'a str),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrderState {
    Open,
    Filled,
    Canceled,
    Rejected,
    RejectedPause,
}
#[derive(Debug, PartialEq, Eq)]
pub struct OrderStatus {
    pub order: OpenOrder,
    pub state: OrderState,
    pub time: i64,
}

impl Venue {
    pub fn account<'a>(
        &'a self,
        market: &'a Market,
        address: &'a str,
    ) -> Result<AccountClient<'a>> {
        self.check(market)?;
        if !hex_id(address, 40) {
            return Err(VenueError::Account);
        }
        Ok(AccountClient {
            venue: self,
            market,
            user: address,
            mode_hint: 0.into(),
        })
    }
}
impl AccountClient<'_> {
    pub(super) async fn query(&self, kind: &str) -> Result<Value> {
        self.venue.info(json!({"type":kind,"user":self.user})).await
    }
    /// Conservative headroom for new orders. Cancellations have a separate allowance.
    pub async fn request_capacity(&self) -> Result<u64> {
        let v = self.query("userRateLimit").await?;
        let cap = v["nRequestsCap"].as_u64().ok_or(Data)?;
        let used = v["nRequestsUsed"].as_u64().ok_or(Data)?;
        Ok(cap.saturating_sub(used))
    }
    pub async fn snapshot(&self, ledger: &Ledger) -> Result<Snapshot> {
        let hint = match self.mode_hint.load(Ordering::Relaxed) {
            1 => false,
            2 => true,
            _ => return self.begin_snapshot().await?.finish(ledger).await,
        };
        let predicted = AccountRead {
            client: self,
            unified: hint,
        };
        let (actual, snapshot) = tokio::try_join!(self.begin_snapshot(), predicted.finish(ledger))?;
        if actual.unified != hint {
            // Never use funds sampled across a mode change.
            return Err(VenueError::Account);
        }
        Ok(snapshot)
    }
    /// Single-use mode check bound to this client. Never cache across audits
    /// or reuse the pre-signing observation for the final recheck.
    pub async fn begin_snapshot(&self) -> Result<AccountRead<'_, '_>> {
        let unified = match self.query("userAbstraction").await?.as_str() {
            Some("disabled") => false,
            Some("unifiedAccount") => true,
            _ => return Err(VenueError::Account),
        };
        self.mode_hint
            .store(if unified { 2 } else { 1 }, Ordering::Relaxed);
        Ok(AccountRead {
            client: self,
            unified,
        })
    }
    pub async fn order_status(&self, key: OrderId<'_>) -> Result<OrderStatus> {
        let oid = match key {
            OrderId::Oid(n) if n != 0 => json!(n),
            OrderId::Cloid(s) if hex_id(s, 32) => json!(s),
            _ => return Err(VenueError::UnknownOrder),
        };
        let v = self
            .venue
            .info(json!({"type":"orderStatus","user":self.user,"oid":oid}))
            .await?;
        if v == json!({"status":"unknownOid"}) {
            return Err(VenueError::MissingOrder);
        }
        parse_status(self.market, key, &v)
    }
}

pub struct AccountRead<'a, 'v> {
    client: &'a AccountClient<'v>,
    unified: bool,
}

impl AccountRead<'_, '_> {
    pub async fn finish(self, ledger: &Ledger) -> Result<Snapshot> {
        let client = self.client;
        let (rates, orders, balances, clearinghouse) = tokio::try_join!(
            client.query("userFees"),
            client.query("frontendOpenOrders"),
            client.query("spotClearinghouseState"),
            async {
                if self.unified {
                    client.query("clearinghouseState").await.map(Some)
                } else {
                    Ok(None)
                }
            }
        )?;
        let fees = parse_fees(&rates)?;
        let (account, open) = parse_account(self.client.market, ledger, &balances, &orders)?;
        if let Some(clearinghouse) = clearinghouse {
            verify_unified_spot_only(&clearinghouse, &balances, &orders, account.total_cash)?;
        }
        Ok(Snapshot {
            account,
            fees,
            open,
        })
    }
}

pub(super) fn verify_unified_spot_only(
    clearinghouse: &Value,
    balances: &Value,
    orders: &Value,
    total_cash: D,
) -> Result<()> {
    if !clearinghouse["assetPositions"]
        .as_array()
        .is_some_and(Vec::is_empty)
    {
        return Err(VenueError::Account);
    }
    for value in [
        &clearinghouse["marginSummary"]["totalNtlPos"],
        &clearinghouse["marginSummary"]["totalMarginUsed"],
        &clearinghouse["crossMarginSummary"]["totalNtlPos"],
        &clearinghouse["crossMarginSummary"]["totalMarginUsed"],
        &clearinghouse["crossMaintenanceMarginUsed"],
    ] {
        if decimal(value).map_err(|_| VenueError::Account)? != D::ZERO {
            return Err(VenueError::Account);
        }
    }
    let available = balances
        .get("tokenToAvailableAfterMaintenance")
        .and_then(Value::as_array)
        .filter(|entries| !entries.is_empty())
        .ok_or(VenueError::Account)?;
    let mut seen_usdc = false;
    for entry in available {
        let pair = entry.as_array().ok_or(VenueError::Account)?;
        if pair.len() != 2 {
            return Err(VenueError::Account);
        }
        let token = pair[0].as_u64().ok_or(VenueError::Account)?;
        let amount = decimal(&pair[1]).map_err(|_| VenueError::Account)?;
        if amount < D::ZERO {
            return Err(VenueError::Account);
        }
        if token == 0 {
            if seen_usdc || amount < total_cash {
                return Err(VenueError::Account);
            }
            seen_usdc = true;
        }
    }
    if !seen_usdc {
        return Err(VenueError::Account);
    }
    for order in orders.as_array().ok_or(VenueError::Account)? {
        let coin = order["coin"].as_str().ok_or(VenueError::Account)?;
        if coin.is_empty() || !(coin.starts_with('@') || coin.contains('/')) {
            return Err(VenueError::Account);
        }
    }
    Ok(())
}

pub(super) fn parse_fees(v: &Value) -> Result<Fees> {
    let maker = decimal(&v["userSpotAddRate"])?;
    let taker = decimal(&v["userSpotCrossRate"])?;
    let referral_discount = decimal(&v["activeReferralDiscount"])?;
    if maker.abs() > dec!(0.05)
        || !(D::ZERO..=dec!(0.05)).contains(&taker)
        || !(D::ZERO..=D::ONE).contains(&referral_discount)
    {
        return Err(Data);
    }
    Ok(Fees {
        maker,
        taker,
        referral_discount,
    })
}

fn balance(rows: &[Value], name: &str, index: u64) -> Result<(D, D)> {
    let mut matches = rows
        .iter()
        .filter(|r| r["coin"] == name || r["token"] == index);
    let row = matches.next().ok_or(VenueError::Account)?;
    if matches.next().is_some() || row["coin"] != name || row["token"] != index {
        return Err(VenueError::Account);
    }
    let (total, hold) = (decimal(&row["total"])?, decimal(&row["hold"])?);
    if hold < D::ZERO || total < hold {
        return Err(VenueError::Account);
    }
    Ok((total, total - hold))
}

pub(super) fn parse_account(
    m: &Market,
    ledger: &Ledger,
    balances: &Value,
    orders: &Value,
) -> Result<(Account, Vec<OpenOrder>)> {
    let rows = balances["balances"].as_array().ok_or(Data)?;
    let base = match m.network {
        Network::Mainnet => 150,
        Network::Testnet => 1105,
    };
    let (total_hype, free_hype) = balance(rows, "HYPE", base)?;
    let (total_cash, free_cash) = balance(rows, "USDC", 0)?;
    let mut a = Account {
        total_hype,
        free_hype,
        total_cash,
        free_cash,
        manual_buys: D::ZERO,
        manual_sells: D::ZERO,
        manual_cost: D::ZERO,
        reported: vec![],
    };
    let mut seen = HashSet::new();
    let mut open = Vec::new();
    let mut held_cash = D::ZERO;
    let mut held_hype = D::ZERO;
    for row in orders.as_array().ok_or(Data)? {
        let coin = row["coin"].as_str().filter(|s| !s.is_empty()).ok_or(Data)?;
        if coin != m.coin {
            continue;
        }
        let o = parse_order(m, row)?;
        if !seen.insert(o.oid) || o.remaining == D::ZERO {
            return Err(Data);
        }
        let known = ledger.active().find(|r| r.oid == Some(o.oid));
        if let Some(r) = known {
            if r.phase != Phase::Open
                || o.cloid.as_deref().is_some_and(|s| s != r.id)
                || r.side != o.side
                || r.price != o.price
                || r.qty != o.qty
                || r.remaining() != o.remaining
            {
                return Err(VenueError::UnknownOrder);
            }
            a.reported.push(o.oid);
        } else if o
            .cloid
            .as_deref()
            .is_some_and(|s| ledger.order(s).is_some())
        {
            return Err(VenueError::UnknownOrder);
        }
        match o.side {
            Side::Buy => {
                let cost = o.price.checked_mul(o.remaining).ok_or(Data)?;
                held_cash = held_cash.checked_add(cost).ok_or(Data)?;
                if known.is_none() {
                    a.manual_buys += o.remaining;
                    a.manual_cost = a.manual_cost.checked_add(cost).ok_or(Data)?;
                }
            }
            Side::Sell => {
                held_hype += o.remaining;
                if known.is_none() {
                    a.manual_sells += o.remaining;
                }
            }
        }
        open.push(o);
    }
    if held_cash > total_cash - free_cash || held_hype > total_hype - free_hype {
        return Err(VenueError::Account);
    }
    if ledger
        .active()
        .any(|o| o.phase == Phase::Open && !o.oid.is_some_and(|oid| seen.contains(&oid)))
    {
        return Err(VenueError::UnknownOrder);
    }
    Ok((a, open))
}

fn parse_order(m: &Market, v: &Value) -> Result<OpenOrder> {
    if v["coin"] != m.coin
        || v["isTrigger"] != false
        || v["reduceOnly"] != false
        || v["orderType"] != "Limit"
    {
        return Err(VenueError::UnknownOrder);
    }
    let cloid = match &v["cloid"] {
        Value::Null => None,
        Value::String(s) if hex_id(s, 32) => Some(s.to_ascii_lowercase()),
        _ => return Err(Data),
    };
    let qty = positive(&v["origSz"])?;
    let remaining = decimal(&v["sz"])?;
    if remaining < D::ZERO
        || remaining > qty
        || qty.normalize().scale() > m.sz_decimals
        || remaining.normalize().scale() > m.sz_decimals
    {
        return Err(Data);
    }
    Ok(OpenOrder {
        oid: id(&v["oid"])?,
        cloid,
        side: side(&v["side"])?,
        price: positive(&v["limitPx"])?,
        qty,
        remaining,
        time: time(&v["timestamp"])?,
    })
}

pub(super) fn parse_status(m: &Market, key: OrderId<'_>, v: &Value) -> Result<OrderStatus> {
    use OrderState::*;
    if v["status"] != "order" {
        return Err(VenueError::UnknownOrder);
    }
    let inner = &v["order"];
    let order = parse_order(m, &inner["order"])?;
    let matches_key = match key {
        OrderId::Oid(oid) => order.oid == oid,
        OrderId::Cloid(c) => order
            .cloid
            .as_deref()
            .is_some_and(|s| c.eq_ignore_ascii_case(s)),
    };
    let time = time(&inner["statusTimestamp"])?;
    if !matches_key || time < order.time || inner["order"]["tif"] != "Alo" {
        return Err(VenueError::UnknownOrder);
    }
    let state = match inner["status"].as_str().ok_or(Data)? {
        "open" if order.remaining > D::ZERO => Open,
        "filled" if order.remaining == D::ZERO => Filled,
        "canceled"
        | "marginCanceled"
        | "vaultWithdrawalCanceled"
        | "openInterestCapCanceled"
        | "selfTradeCanceled"
        | "reduceOnlyCanceled"
        | "siblingFilledCanceled"
        | "delistedCanceled"
        | "liquidatedCanceled"
        | "scheduledCancel" => Canceled,
        "badAloPxRejected" if order.remaining == order.qty => Rejected,
        "rejected"
        | "tickRejected"
        | "minTradeNtlRejected"
        | "minTradeSpotNtlRejected"
        | "insufficientSpotBalanceRejected"
        | "oracleRejected"
            if order.remaining == order.qty =>
        {
            RejectedPause
        }
        _ => return Err(VenueError::UnknownOrder),
    };
    Ok(OrderStatus { order, state, time })
}
