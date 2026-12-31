//! HYPE/USDC spot metadata, executable precision and unsigned actions.
use rust_decimal::{Decimal, RoundingStrategy, dec};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Local batch limit for four levels per side in a single signed action.
pub const MAX_BATCH_ORDERS: usize = 8;
pub const MIN_ORDER: Decimal = dec!(10.50);
pub(crate) fn minimum(price: Decimal, scale: u32) -> Decimal {
    (MIN_ORDER / price).round_dp_with_strategy(scale, RoundingStrategy::ToPositiveInfinity)
}
pub(crate) fn minimum_buy(price: Decimal, scale: u32, fee: Decimal) -> Decimal {
    let net = minimum(price, scale);
    if fee > Decimal::ZERO && fee < Decimal::ONE {
        (net / (Decimal::ONE - fee))
            .round_dp_with_strategy(scale, RoundingStrategy::ToPositiveInfinity)
    } else {
        net
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Network {
    Mainnet,
    Testnet,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Buy,
    Sell,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum MarketError {
    #[error("missing, ambiguous or mismatched HYPE/USDC spot metadata")]
    Metadata,
    #[error("invalid price or price precision")]
    Price,
    #[error("invalid size or size precision")]
    Quantity,
    #[error("invalid price bounds or price outside them")]
    Bounds,
    #[error("invalid book or order would cross")]
    Book,
    #[error("notional below 10.50 USDC or overflow")]
    Notional,
    #[error("expected a 0x-prefixed 128-bit client order id")]
    Cloid,
    #[error("registered and open orders do not establish ownership")]
    Ownership,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Market {
    pub network: Network,
    pub coin: String,
    pub spot_index: u32,
    pub asset: u32,
    pub sz_decimals: u32,
}

impl Network {
    pub fn spot_asset(self) -> u32 {
        10_000 + self.identity().1
    }

    pub fn base_token(self) -> u64 {
        u64::from(self.identity().0)
    }

    pub fn api_origin(self) -> &'static str {
        match self {
            Self::Mainnet => "https://api.hyperliquid.xyz",
            Self::Testnet => "https://api.hyperliquid-testnet.xyz",
        }
    }

    pub fn ws_url(self) -> &'static str {
        match self {
            Self::Mainnet => "wss://api.hyperliquid.xyz/ws",
            Self::Testnet => "wss://api.hyperliquid-testnet.xyz/ws",
        }
    }

    // Pin each network's spotMeta identity so an unexpected listing cannot redirect orders.
    fn identity(self) -> (u32, u32, &'static str) {
        match self {
            Self::Mainnet => (150, 107, "@107"),
            Self::Testnet => (1105, 1035, "@1035"),
        }
    }
}

#[derive(Deserialize)]
struct Token {
    name: String,
    index: u32,
    #[serde(rename = "szDecimals")]
    sz_decimals: Option<u32>,
}

#[derive(Deserialize)]
struct Pair {
    name: String,
    index: u32,
    tokens: [u32; 2],
}

#[derive(Deserialize)]
struct SpotMeta {
    tokens: Vec<Token>,
    universe: Vec<Pair>,
}

fn unique<T>(mut matches: impl Iterator<Item = T>) -> Result<T, MarketError> {
    let first = matches.next().ok_or(MarketError::Metadata)?;
    if matches.next().is_some() {
        return Err(MarketError::Metadata);
    }
    Ok(first)
}

impl Market {
    pub fn resolve(network: Network, meta: &Value) -> Result<Self, MarketError> {
        let meta = SpotMeta::deserialize(meta).map_err(|_| MarketError::Metadata)?;
        let (base, spot_index, coin) = network.identity();
        // A collision on either the label or the index makes the mapping ambiguous.
        let token = |name: &str, index: u32| {
            let t = unique(
                meta.tokens
                    .iter()
                    .filter(|t| t.name == name || t.index == index),
            )?;
            if t.name != name || t.index != index {
                return Err(MarketError::Metadata);
            }
            Ok(t)
        };
        let hype = token("HYPE", base)?;
        token("USDC", 0)?;
        let pair = unique(
            meta.universe
                .iter()
                .filter(|p| p.index == spot_index || p.name == coin || p.tokens == [base, 0]),
        )?;
        if pair.index != spot_index || pair.name != coin || pair.tokens != [base, 0] {
            return Err(MarketError::Metadata);
        }
        let market = Self {
            network,
            coin: pair.name.clone(),
            spot_index: pair.index,
            asset: network.spot_asset(),
            sz_decimals: hype.sz_decimals.ok_or(MarketError::Metadata)?,
        };
        market.validate()?;
        Ok(market)
    }

    fn validate(&self) -> Result<(), MarketError> {
        let (_, index, coin) = self.network.identity();
        if self.coin != coin
            || self.spot_index != index
            || self.asset != self.network.spot_asset()
            || self.sz_decimals > 8
        {
            return Err(MarketError::Metadata);
        }
        Ok(())
    }

    pub fn price(&self, side: Side, raw: Decimal) -> Result<Decimal, MarketError> {
        self.validate()?;
        round_price(side, raw, self.sz_decimals)
    }

    pub fn quantity(&self, raw: Decimal) -> Result<Decimal, MarketError> {
        self.validate()?;
        let quantity = raw.trunc_with_scale(self.sz_decimals);
        (quantity > Decimal::ZERO)
            .then(|| quantity.normalize())
            .ok_or(MarketError::Quantity)
    }

    /// Check the exact amounts reserved by the caller. Never requote a reserved order.
    pub fn alo_order(
        &self,
        side: Side,
        price: Decimal,
        quantity: Decimal,
        cloid: &str,
        bounds: QuoteBounds,
    ) -> Result<AloOrder, MarketError> {
        if self.price(side, price)? != price {
            return Err(MarketError::Price);
        }
        if self.quantity(quantity)? != quantity {
            return Err(MarketError::Quantity);
        }
        if bounds.min_price <= Decimal::ZERO || price < bounds.min_price || price > bounds.max_price
        {
            return Err(MarketError::Bounds);
        }
        if bounds.best_bid <= Decimal::ZERO
            || bounds.best_bid >= bounds.best_ask
            || (side == Side::Buy && price >= bounds.best_ask)
            || (side == Side::Sell && price <= bounds.best_bid)
        {
            return Err(MarketError::Book);
        }
        if price.checked_mul(quantity).is_none_or(|n| n < MIN_ORDER) {
            return Err(MarketError::Notional);
        }
        validate_cloid(cloid)?;
        Ok(AloOrder {
            kind: "order",
            orders: vec![Order {
                a: self.asset,
                b: side == Side::Buy,
                p: price.normalize().to_string(),
                s: quantity.normalize().to_string(),
                r: false,
                t: OrderType {
                    limit: Limit { tif: "Alo" },
                },
                c: cloid.to_owned(),
            }],
            grouping: "na",
        })
    }

    /// The caller supplies a persisted registry entry and an independently observed open order.
    pub fn cancel_owned(
        &self,
        account: &str,
        registered: OrderIdentity<'_>,
        open: OrderIdentity<'_>,
    ) -> Result<OwnedCancel, MarketError> {
        self.validate()?;
        if registered != open
            || open.network != self.network
            || open.asset != self.asset
            || account.trim().is_empty()
            || open.account != account
            || open.oid == 0
        {
            return Err(MarketError::Ownership);
        }
        validate_cloid(open.cloid)?;
        Ok(OwnedCancel {
            kind: "cancel",
            owner: account.to_owned(),
            cloids: vec![open.cloid.to_owned()],
            cancels: vec![Cancel {
                a: self.asset,
                o: open.oid,
            }],
        })
    }
}

/// Fixed mainnet snapshot for offline simulations only.
pub fn mainnet_fixture() -> Market {
    let network = Network::Mainnet;
    let (_, spot_index, coin) = network.identity();
    Market {
        network,
        coin: coin.to_owned(),
        spot_index,
        asset: network.spot_asset(),
        sz_decimals: 2,
    }
}

fn validate_cloid(cloid: &str) -> Result<(), MarketError> {
    if !crate::hex_id(cloid, 32) {
        return Err(MarketError::Cloid);
    }
    Ok(())
}

pub fn round_price(side: Side, raw: Decimal, sz_decimals: u32) -> Result<Decimal, MarketError> {
    if sz_decimals > 8 || raw <= Decimal::ZERO {
        return Err(MarketError::Price);
    }
    // At most three fractional places on the strategy grid. Integers are always legal.
    let places = if raw >= dec!(10000) {
        0
    } else if raw >= dec!(1000) {
        1
    } else if raw >= dec!(100) {
        2
    } else {
        3
    };
    let direction = match side {
        Side::Buy => RoundingStrategy::ToNegativeInfinity,
        Side::Sell => RoundingStrategy::ToPositiveInfinity,
    };
    let price = raw.round_dp_with_strategy(places.min(8 - sz_decimals), direction);
    (price > Decimal::ZERO)
        .then(|| price.normalize())
        .ok_or(MarketError::Price)
}

#[derive(Clone, Copy, Debug)]
pub struct QuoteBounds {
    pub min_price: Decimal,
    pub max_price: Decimal,
    pub best_bid: Decimal,
    pub best_ask: Decimal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OrderIdentity<'a> {
    pub network: Network,
    pub account: &'a str,
    pub asset: u32,
    pub side: Side,
    pub cloid: &'a str,
    pub oid: u64,
}

/// Combining actions has its own error type. Single-order callers can
/// continue to match the released MarketError variants exhaustively.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("invalid, mixed or duplicate order batch")]
pub struct BatchError;

// Serialize only. Private fields keep tif, reduce-only and the target of a cancel fixed.
#[derive(Clone, Debug, Serialize)]
pub struct AloOrder {
    #[serde(rename = "type")]
    kind: &'static str,
    orders: Vec<Order>,
    grouping: &'static str,
}

impl AloOrder {
    pub fn matches_ids(&self, ids: &[String], asset: u32) -> bool {
        self.len() == ids.len()
            && self
                .orders
                .iter()
                .zip(ids)
                .all(|(o, id)| o.a == asset && &o.c == id)
    }
    pub fn append(&mut self, other: Self) -> Result<(), BatchError> {
        if self.orders.is_empty()
            || other.orders.is_empty()
            || self.len() + other.len() > MAX_BATCH_ORDERS
        {
            return Err(BatchError);
        }
        let asset = self.orders[0].a;
        let mut ids = std::collections::BTreeSet::new();
        let mut prices = std::collections::BTreeSet::new();
        for order in self.orders.iter().chain(&other.orders) {
            if order.a != asset
                || !ids.insert(order.c.to_ascii_lowercase())
                || !prices.insert(&order.p)
            {
                return Err(BatchError);
            }
        }
        self.orders.extend(other.orders);
        Ok(())
    }
    pub fn len(&self) -> usize {
        self.orders.len()
    }
    pub fn is_empty(&self) -> bool {
        self.orders.is_empty()
    }
}

#[derive(Clone, Debug, Serialize)]
struct Order {
    a: u32,
    b: bool,
    p: String,
    s: String,
    r: bool,
    t: OrderType,
    c: String,
}

#[derive(Clone, Debug, Serialize)]
struct OrderType {
    limit: Limit,
}

#[derive(Clone, Debug, Serialize)]
struct Limit {
    tif: &'static str,
}

#[derive(Clone, Debug, Serialize)]
pub struct OwnedCancel {
    #[serde(rename = "type")]
    kind: &'static str,
    cancels: Vec<Cancel>,
    #[serde(skip)]
    owner: String,
    #[serde(skip)]
    cloids: Vec<String>,
}

impl OwnedCancel {
    pub fn matches_ids(&self, ids: &[String], account: &str, asset: u32) -> bool {
        self.cloids == ids
            && self.owner.eq_ignore_ascii_case(account)
            && self.len() == ids.len()
            && self.cancels.iter().all(|o| o.a == asset && o.o != 0)
    }
    pub fn append(&mut self, other: Self) -> Result<(), BatchError> {
        if self.cancels.is_empty()
            || other.cancels.is_empty()
            || self.len() + other.len() > MAX_BATCH_ORDERS
            || !self.owner.eq_ignore_ascii_case(&other.owner)
        {
            return Err(BatchError);
        }
        let asset = self.cancels[0].a;
        let mut ids = std::collections::BTreeSet::new();
        for cancel in self.cancels.iter().chain(&other.cancels) {
            if cancel.a != asset || !ids.insert(cancel.o) {
                return Err(BatchError);
            }
        }
        let mut cloids = std::collections::BTreeSet::new();
        if self
            .cloids
            .iter()
            .chain(&other.cloids)
            .any(|id| !cloids.insert(id.to_ascii_lowercase()))
        {
            return Err(BatchError);
        }
        self.cloids.extend(other.cloids);
        self.cancels.extend(other.cancels);
        Ok(())
    }
    pub fn len(&self) -> usize {
        self.cancels.len()
    }
    pub fn is_empty(&self) -> bool {
        self.cancels.is_empty()
    }
}

#[derive(Clone, Debug, Serialize)]
struct Cancel {
    a: u32,
    o: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use Network::{Mainnet, Testnet};
    use Side::{Buy, Sell};
    use serde_json::json;

    const CLOID: &str = "0x1234567890abcdef1234567890abcdef";

    fn meta() -> Value {
        json!({
            "tokens": [{"name":"HYPE","index":150,"szDecimals":2}, {"name":"USDC","index":0,"szDecimals":8}],
            "universe": [{"name":"@107","index":107,"tokens":[150,0]}]
        })
    }

    #[test]
    fn append_batch_rejects_later_asset_price_and_id_changes_atomically() {
        let m = mainnet_fixture();
        let quote = |i: u32| {
            m.alo_order(
                Buy,
                dec!(60) + Decimal::from(i),
                dec!(0.2),
                &format!("0x{:032x}", i + 1),
                QuoteBounds {
                    min_price: dec!(50),
                    max_price: dec!(100),
                    best_bid: dec!(70),
                    best_ask: dec!(71),
                },
            )
            .unwrap()
        };
        let mut batch = quote(0);
        assert!(!batch.is_empty());
        for i in 1..8 {
            batch.append(quote(i)).unwrap();
        }
        let original = serde_json::to_value(&batch).unwrap();
        assert_eq!(batch.len(), 8);
        assert_eq!(batch.append(quote(8)), Err(BatchError));
        assert_eq!(serde_json::to_value(&batch).unwrap(), original);
        for patch in 0..3 {
            let mut one = quote(0);
            let mut bad = quote(1);
            match patch {
                0 => bad.orders[0].a += 1,
                1 => bad.orders[0].p = one.orders[0].p.clone(),
                _ => bad.orders[0].c = one.orders[0].c.to_ascii_uppercase(),
            }
            assert_eq!(one.append(bad), Err(BatchError));
            assert_eq!(one.len(), 1);
        }
        let cancel = |oid, cloid: &str, owner: &str| {
            let row = OrderIdentity {
                account: owner,
                network: m.network,
                asset: m.asset,
                side: Buy,
                cloid,
                oid,
            };
            m.cancel_owned(owner, row, row).unwrap()
        };
        let owner = "test-owner";
        let id = "0xabcdefabcdefabcdefabcdefabcdefab";
        let mut batch = cancel(1, id, owner);
        assert!(!batch.is_empty());
        assert_eq!(
            batch.append(cancel(
                2,
                &format!("0x{}", id[2..].to_ascii_uppercase()),
                owner
            )),
            Err(BatchError)
        );
        assert_eq!(
            batch.append(cancel(2, CLOID, "other-owner")),
            Err(BatchError)
        );
        assert_eq!(batch.append(cancel(1, CLOID, owner)), Err(BatchError));
        batch.append(cancel(2, CLOID, owner)).unwrap();
        let ids = [id.to_owned(), CLOID.to_owned()];
        assert!(batch.matches_ids(&ids, owner, batch.cancels[0].a));
        assert!(!batch.matches_ids(&[ids[1].clone(), ids[0].clone()], owner, batch.cancels[0].a));
        let mut foreign = cancel(3, "0xeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee", owner);
        foreign.cancels[0].a += 1;
        assert_eq!(batch.append(foreign), Err(BatchError));
        assert_eq!(
            serde_json::to_value(batch).unwrap(),
            json!({"type":"cancel","cancels":[{"a":10107,"o":1},{"a":10107,"o":2}]})
        );
    }

    #[test]
    fn network_identity_uses_explicit_indices() {
        let mut data = meta();
        assert_eq!(Market::resolve(Mainnet, &data).unwrap(), mainnet_fixture());
        assert!(Market::resolve(Testnet, &data).is_err());
        data["tokens"][0]["index"] = json!(1105);
        data["universe"][0] = json!({"name":"@1035","index":1035,"tokens":[1105,0]});
        let test = Market::resolve(Testnet, &data).unwrap();
        assert_eq!(
            (test.asset, test.spot_index, test.coin.as_str()),
            (11035, 1035, "@1035")
        );
        assert!(Market::resolve(Mainnet, &data).is_err());
        assert_eq!(json!([test.network]), json!(["testnet"]));
        assert_eq!(serde_json::from_value::<Side>(json!("sell")).unwrap(), Sell);
    }

    #[test]
    fn rejects_ambiguous_or_spoofed_pairs() {
        for (path, value) in [
            ("/tokens/0/szDecimals", json!(9)),
            ("/tokens/0/szDecimals", Value::Null),
            ("/tokens/0/index", json!(151)),
            ("/tokens/1/name", json!("USD")),
            ("/universe/0/name", json!("HYPE/USDC")),
            ("/universe/0/index", json!(u32::MAX)),
            ("/universe/0/tokens", json!([0, 150])),
            ("/universe/0/tokens", json!([150, 0, 2])),
        ] {
            let mut data = meta();
            *data.pointer_mut(path).unwrap() = value;
            assert_eq!(
                Market::resolve(Mainnet, &data),
                Err(MarketError::Metadata),
                "{path}"
            );
        }
        for (field, extra) in [
            ("tokens", json!({"name":"HYPE","index":9})),
            ("tokens", json!({"name":"FAKE","index":0})),
            ("universe", json!({"name":"@107","index":9,"tokens":[9,0]})),
            ("universe", json!({"name":"@9","index":9,"tokens":[150,0]})),
        ] {
            let mut data = meta();
            data[field].as_array_mut().unwrap().push(extra);
            assert!(Market::resolve(Mainnet, &data).is_err());
        }
    }

    #[test]
    fn price_intersects_strategy_tick_significant_digits_and_spot_precision() {
        let mut market = mainnet_fixture();
        for (raw, bid, ask) in [
            (dec!(0.0019), dec!(0.001), dec!(0.002)),
            (dec!(99.9999), dec!(99.999), dec!(100)),
            (dec!(100.001), dec!(100), dec!(100.01)),
            (dec!(1234.56), dec!(1234.5), dec!(1234.6)),
            (dec!(12345.6), dec!(12345), dec!(12346)),
            (dec!(123456), dec!(123456), dec!(123456)),
            (Decimal::MAX, Decimal::MAX, Decimal::MAX),
        ] {
            assert_eq!(market.price(Buy, raw).unwrap(), bid);
            assert_eq!(market.price(Sell, raw).unwrap(), ask);
        }
        assert_eq!(market.quantity(dec!(1.2399)).unwrap(), dec!(1.23));
        assert!(market.quantity(dec!(0.009)).is_err());
        assert!(market.price(Buy, dec!(0.0009)).is_err());
        for invalid in [Decimal::ZERO, Decimal::MIN] {
            assert!(market.price(Sell, invalid).is_err());
            assert!(market.quantity(invalid).is_err());
        }
        market.sz_decimals = 7;
        assert_eq!(market.price(Sell, dec!(83.001)).unwrap(), dec!(83.1));
        market.sz_decimals = 9;
        assert!(market.price(Sell, dec!(83)).is_err());
    }

    fn bounds() -> QuoteBounds {
        QuoteBounds {
            min_price: dec!(35),
            max_price: dec!(37),
            best_bid: dec!(35),
            best_ask: dec!(37),
        }
    }

    #[test]
    fn order_is_alo_only_and_checks_reserved_amounts() {
        let m = mainnet_fixture();
        let order = m
            .alo_order(Buy, dec!(35.00), dec!(0.300), CLOID, bounds())
            .unwrap();
        assert_eq!(
            json!(order),
            json!({"type":"order","orders":[{
            "a":10107,"b":true,"p":"35","s":"0.3","r":false,"t":{"limit":{"tif":"Alo"}},"c":CLOID
        }],"grouping":"na"})
        );
        let sell = m
            .alo_order(Sell, dec!(37), dec!(1), CLOID, bounds())
            .unwrap();
        assert_eq!(json!(sell)["orders"][0]["b"], false);
        for (side, px, qty, error) in [
            (Buy, dec!(35), dec!(0.29), MarketError::Notional),
            (Sell, dec!(35.0001), dec!(1), MarketError::Price),
            (Buy, dec!(35), dec!(0.309), MarketError::Quantity),
            (Buy, dec!(37), dec!(1), MarketError::Book),
            (Sell, dec!(35), dec!(1), MarketError::Book),
            (Sell, dec!(38), dec!(1), MarketError::Bounds),
            (Buy, dec!(34), dec!(1), MarketError::Bounds),
            (Sell, dec!(37), Decimal::MAX, MarketError::Notional),
        ] {
            assert_eq!(
                m.alo_order(side, px, qty, CLOID, bounds()).unwrap_err(),
                error
            );
        }
        for invalid in ["", "0x01", "0x1234567890abcdef1234567890abcdeg"] {
            assert!(
                m.alo_order(Buy, dec!(35), dec!(1), invalid, bounds())
                    .is_err()
            );
        }
    }

    #[test]
    fn cancel_needs_matching_registered_and_open_order_for_selected_account() {
        let m = mainnet_fixture();
        let registered = OrderIdentity {
            network: Mainnet,
            account: "sim",
            asset: m.asset,
            side: Buy,
            cloid: CLOID,
            oid: 42,
        };
        let cancel = m.cancel_owned("sim", registered, registered).unwrap();
        assert_eq!(
            json!(cancel),
            json!({"type":"cancel","cancels":[{"a":10107,"o":42}]})
        );
        for open in [
            OrderIdentity {
                oid: 43,
                ..registered
            },
            OrderIdentity {
                side: Sell,
                ..registered
            },
            OrderIdentity {
                account: "other",
                ..registered
            },
            OrderIdentity {
                cloid: "",
                ..registered
            },
            OrderIdentity {
                asset: 107,
                ..registered
            },
            OrderIdentity {
                network: Testnet,
                ..registered
            },
        ] {
            assert!(m.cancel_owned("sim", registered, open).is_err());
        }
        assert!(m.cancel_owned("other", registered, registered).is_err());
        let manual = OrderIdentity {
            cloid: "",
            ..registered
        };
        assert!(m.cancel_owned("sim", manual, manual).is_err());
    }
}
