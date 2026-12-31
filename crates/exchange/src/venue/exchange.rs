use super::*;
use grid_engine::hex_id;

// Inspect only. Transmit the original bytes so signed field order never changes.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Envelope {
    action: Action,
    nonce: u64,
    signature: Signature,
    vault_address: Option<String>,
    expires_after: Option<i64>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Signature {
    r: String,
    s: String,
    v: u8,
}
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
enum Action {
    Order {
        orders: Vec<Order>,
        grouping: String,
    },
    Cancel {
        cancels: Vec<Cancel>,
    },
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Order {
    a: u32,
    b: bool,
    p: String,
    s: String,
    r: bool,
    t: Kind,
    c: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Kind {
    limit: Limit,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Limit {
    tif: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cancel {
    a: u32,
    o: u64,
}

impl Action {
    fn len(&self) -> usize {
        match self {
            Self::Order { orders, .. } => orders.len(),
            Self::Cancel { cancels } => cancels.len(),
        }
    }
    fn validate(&self, m: &Market) -> Result<()> {
        use std::collections::BTreeSet;
        if !(1..=MAX_BATCH_ORDERS).contains(&self.len()) {
            return Err(Data);
        }
        let mut ids = BTreeSet::new();
        let mut prices = BTreeSet::new();
        match self {
            Self::Order { orders, grouping } => {
                if grouping != "na" {
                    return Err(Data);
                }
                for o in orders {
                    let price = positive(&json!(o.p))?;
                    let size = positive(&json!(o.s))?;
                    let side = if o.b { Side::Buy } else { Side::Sell };
                    if o.a != m.asset
                        || o.r
                        || o.t.limit.tif != "Alo"
                        || !hex_id(&o.c, 32)
                        || !ids.insert(o.c.to_ascii_lowercase())
                        || !prices.insert(price)
                        || price.normalize().to_string() != o.p
                        || size.normalize().to_string() != o.s
                        || m.price(side, price) != Ok(price)
                        || m.quantity(size) != Ok(size)
                        || price
                            .checked_mul(size)
                            .is_none_or(|n| n < grid_engine::ledger::MIN_ORDER)
                    {
                        return Err(Data);
                    }
                }
            }
            Self::Cancel { cancels } => {
                for c in cancels {
                    if c.a != m.asset || c.o == 0 || !ids.insert(c.o.to_string()) {
                        return Err(Data);
                    }
                }
            }
        }
        Ok(())
    }
}

impl AccountClient<'_> {
    /// Single-order compatibility wrapper. A batch is never implicitly accepted here.
    pub async fn submit(&self, signed: Vec<u8>) -> Outcome {
        self.submit_batch(signed, 1)
            .await
            .into_iter()
            .next()
            .unwrap_or(Outcome::NotSent)
    }

    /// Persist every member's reservation before dispatch. Responses keep request
    /// order; unknown members retain their reservations for independent reconciliation.
    /// Invalid counts do not send and return at most eight NotSent outcomes.
    pub async fn submit_batch(&self, signed: Vec<u8>, expected: usize) -> Vec<Outcome> {
        let not_sent = || vec![Outcome::NotSent; expected.min(MAX_BATCH_ORDERS)];
        if !(1..=MAX_BATCH_ORDERS).contains(&expected) || signed.len() > 16_384 {
            return not_sent();
        }
        let Ok(body) = serde_json::from_slice::<Envelope>(&signed) else {
            return not_sent();
        };
        let sig = &body.signature;
        if body.action.len() != expected
            || body.nonce == 0
            || !matches!(sig.v, 27 | 28)
            || !hex_id(&sig.r, 64)
            || !hex_id(&sig.s, 64)
            || body
                .vault_address
                .as_ref()
                .is_some_and(|a| !a.eq_ignore_ascii_case(self.user))
            || body
                .expires_after
                .is_some_and(|t| !wall_ms().is_ok_and(|now| now < t))
            || body.action.validate(self.market).is_err()
        {
            return not_sent();
        }
        let ceiling = if matches!(body.action, Action::Cancel { .. }) {
            1200
        } else {
            1000
        };
        if reserve(1, ceiling).is_err() {
            return not_sent();
        }
        match self.venue.post("/exchange", signed).await {
            Ok(bytes) => parse_outcomes(&body.action, &bytes),
            Err(reason) => {
                eprintln!("exchange submission uncertain: {reason}");
                vec![Outcome::Unknown; expected]
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    status: String,
    response: Response,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Response {
    #[serde(rename = "type")]
    kind: String,
    data: DataRows,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DataRows {
    statuses: Vec<Status>,
}
#[derive(Deserialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
enum Status {
    Resting {
        oid: u64,
        cloid: Option<String>,
    },
    Filled {
        oid: u64,
        cloid: Option<String>,
        #[serde(rename = "totalSz")]
        size: String,
        #[serde(rename = "avgPx")]
        price: String,
    },
    Error(String),
    Success,
}
fn rejection(reason: &str) -> Outcome {
    match reason.trim_end_matches('.') {
        "BadAloPx" | "Post only order would have immediately matched" => Outcome::Rejected,
        text if text.starts_with("Post only order would have immediately matched, bbo was ") => {
            Outcome::Rejected
        }
        "Tick"
        | "MinTradeNtl"
        | "MinTradeSpotNtl"
        | "InsufficientSpotBalance"
        | "Price must be divisible by tick size"
        | "Order must have minimum value of $10"
        | "Order must have minimum value of 10 USDC"
        | "Order price too far from oracle"
        | "Order has insufficient spot balance to trade"
        | "(Spot-only) Order has insufficient spot balance to trade" => Outcome::RejectedPause,
        _ => Outcome::Unknown,
    }
}
#[cfg(test)]
fn parse_outcome(action: &Action, bytes: &[u8]) -> Outcome {
    if action.len() != 1 {
        return Outcome::Unknown;
    }
    parse_outcomes(action, bytes)
        .into_iter()
        .next()
        .unwrap_or(Outcome::Unknown)
}

fn parse_outcomes(action: &Action, bytes: &[u8]) -> Vec<Outcome> {
    let unknown = || vec![Outcome::Unknown; action.len()];
    let Ok(reply) = serde_json::from_slice::<Reply>(bytes) else {
        // An explicit action-wide rejection can apply to all members only when
        // its recognized reason guarantees rejection. Other errors remain unknown.
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Rejected {
            status: String,
            response: String,
        }
        if let Ok(err) = serde_json::from_slice::<Rejected>(bytes)
            && err.status == "err"
        {
            return vec![rejection(&err.response); action.len()];
        }
        return unknown();
    };
    if reply.status != "ok" || reply.response.data.statuses.len() != action.len() {
        return unknown();
    }
    let statuses = reply.response.data.statuses;
    match (action, reply.response.kind.as_str()) {
        (Action::Order { orders, .. }, "order") => {
            let mut ids = std::collections::BTreeSet::new();
            for (o, s) in orders.iter().zip(&statuses) {
                if let Status::Resting { oid, cloid } | Status::Filled { oid, cloid, .. } = s
                    && (*oid == 0
                        || !ids.insert(*oid)
                        || cloid
                            .as_ref()
                            .is_some_and(|c| !c.eq_ignore_ascii_case(&o.c)))
                {
                    return unknown();
                }
            }
            orders
                .iter()
                .zip(statuses)
                .map(|(o, s)| match s {
                    Status::Resting { oid, .. } => Outcome::Resting(oid),
                    Status::Filled {
                        oid, size, price, ..
                    } if positive(&json!(price)).is_ok()
                        && positive(&json!(size))
                            .is_ok_and(|n| D::from_str_exact(&o.s) == Ok(n)) =>
                    {
                        Outcome::Filled(oid)
                    }
                    Status::Error(e) => rejection(&e),
                    _ => Outcome::Unknown,
                })
                .collect()
        }
        (Action::Cancel { .. }, "cancel") => statuses
            .into_iter()
            .map(|s| match s {
                Status::Success => Outcome::Canceled,
                // Missing-order errors do not prove a terminal state or release funds.
                _ => Outcome::Unknown,
            })
            .collect(),
        _ => unknown(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use grid_engine::market::mainnet_fixture;
    const C: &str = "0x1234567890abcdef1234567890abcdef";
    fn order() -> Value {
        json!({"type":"order","orders":[{"a":10107,"b":true,"p":"80","s":"1","t":{"limit":{"tif":"Alo"}},"r":false,"c":C}],"grouping":"na"})
    }
    fn reply(kind: &str, statuses: Value) -> Vec<u8> {
        serde_json::to_vec(
            &json!({"status":"ok","response":{"type":kind,"data":{"statuses":statuses}}}),
        )
        .unwrap()
    }
    #[tokio::test]
    async fn local_invalid_envelope_fails_before_network() {
        let v = Venue::new(Network::Mainnet).unwrap();
        let market = mainnet_fixture();
        let client = v
            .account(&market, "0x1111111111111111111111111111111111111111")
            .unwrap();
        assert_eq!(client.submit(vec![]).await, Outcome::NotSent);
        assert_eq!(client.submit(vec![0; 16385]).await, Outcome::NotSent);
        let oversized = format!("{{\"padding\":\"{}\"}}", "a".repeat(16_385)).into_bytes();
        assert_eq!(client.submit(oversized).await, Outcome::NotSent);
    }
    #[test]
    fn only_single_canonical_spot_actions() {
        let m = mainnet_fixture();
        let valid =
            |v: Value| serde_json::from_value::<Action>(v).is_ok_and(|a| a.validate(&m).is_ok());
        assert!(valid(order()));
        for (key, value) in [
            ("a", json!(11035)),
            ("p", json!(80)),
            ("p", json!("80.00")),
            ("s", json!("0.001")),
            ("t", json!({"limit":{"tif":"Gtc"}})),
            ("r", json!(true)),
            ("c", json!("0x00000000000000000000000000000000")),
        ] {
            let mut v = order();
            v["orders"][0][key] = value;
            assert!(!valid(v));
        }
        let mut v = order();
        v["orders"] = json!([v["orders"][0], v["orders"][0]]);
        assert!(!valid(v));
        assert!(!valid(json!({"type":"scheduleCancel"})));
    }
    #[test]
    fn strict_single_status_no_raw_errors() {
        let a = serde_json::from_value(order()).unwrap();
        let parse = |s| parse_outcome(&a, &reply("order", s));
        assert_eq!(
            parse(json!([{"resting":{"oid":7,"cloid":C}}])),
            Outcome::Resting(7)
        );
        assert_eq!(
            parse(json!([{"filled":{"oid":7,"totalSz":"1.0","avgPx":"80"}}])),
            Outcome::Filled(7)
        );
        assert_eq!(
            parse(json!([{"error":"Post only order would have immediately matched"}])),
            Outcome::Rejected
        );
        for reason in [
            "Tick",
            "MinTradeSpotNtl",
            "InsufficientSpotBalance",
            "Order price too far from oracle",
        ] {
            assert_eq!(parse(json!([{"error":reason}])), Outcome::RejectedPause);
        }
        for s in [
            json!([]),
            json!(["success"]),
            json!([{"error":"internal timeout"}]),
            json!([{"resting":{"oid":0}}]),
            json!([{"filled":{"oid":7}}]),
            json!([{"resting":{"oid":7,"cloid":"other"}}]),
            json!([{"error":"no"},{"resting":{"oid":7}}]),
            json!([{"error":"no","resting":{"oid":7}}]),
        ] {
            assert_eq!(parse(s), Outcome::Unknown);
        }
        assert_eq!(parse_outcome(&a, b"{"), Outcome::Unknown);
        let cancel =
            serde_json::from_value(json!({"type":"cancel","cancels":[{"a":10107,"o":7}]})).unwrap();
        assert_eq!(
            parse_outcome(&cancel, &reply("cancel", json!(["success"]))),
            Outcome::Canceled
        );
        assert_eq!(
            parse_outcome(&cancel, &reply("cancel", json!([{"error":"MissingOrder"}]))),
            Outcome::Unknown
        );
        assert_eq!(
            parse_outcome(&cancel, &reply("order", json!([{"error":"anything"}]))),
            Outcome::Unknown
        );
    }
    fn batch(n: usize) -> Value {
        let mut a = order();
        let rows = (0..n)
            .map(|i| {
                let mut o = a["orders"][0].clone();
                o["c"] = json!(format!("0x{:032x}", i + 1));
                o["p"] = json!((80 + i).to_string());
                o
            })
            .collect::<Vec<_>>();
        a["orders"] = json!(rows);
        a
    }

    #[test]
    fn batch_validates_every_member_and_unique_identity() {
        let market = mainnet_fixture();
        let valid = |a: Value| {
            serde_json::from_value::<Action>(a).is_ok_and(|a| a.validate(&market).is_ok())
        };
        for n in 1..=8 {
            assert!(valid(batch(n)));
        }
        for n in [0, 9] {
            assert!(!valid(batch(n)));
        }
        for (key, v) in [
            ("a", json!(11035)),
            ("p", json!("80")),
            ("s", json!("0.01")),
            ("r", json!(true)),
            ("c", json!(format!("0x{:032x}", 1))),
        ] {
            let mut a = batch(2);
            a["orders"][1][key] = v;
            assert!(!valid(a));
        }
        assert!(valid(
            json!({"type":"cancel","cancels":[{"a":10107,"o":1},{"a":10107,"o":2}]})
        ));
        for rows in [
            json!([]),
            json!([{"a":10107,"o":1},{"a":10107,"o":1}]),
            json!([{"a":10107,"o":1},{"a":10107,"o":0}]),
            json!([{"a":10107,"o":1},{"a":11035,"o":2}]),
        ] {
            assert!(!valid(json!({"type":"cancel","cancels":rows})));
        }
    }

    #[test]
    fn batch_receipts_bind_members_and_preserve_partial_results() {
        let a: Action = serde_json::from_value(batch(4)).unwrap();
        let rows = json!([
            {"resting":{"oid":11,"cloid":format!("0x{:032x}",1)}},
            {"error":"BadAloPx"},
            {"filled":{"oid":12,"cloid":format!("0x{:032x}",3),"totalSz":"1","avgPx":"82"}},
            {"error":"InsufficientSpotBalance"}
        ]);
        assert_eq!(
            parse_outcomes(&a, &reply("order", rows.clone())),
            vec![
                Outcome::Resting(11),
                Outcome::Rejected,
                Outcome::Filled(12),
                Outcome::RejectedPause
            ]
        );
        for rows in [
            json!([]),
            json!([{"resting":{"oid":11}}]),
            {
                let mut r = rows.clone();
                r[2]["filled"]["oid"] = json!(11);
                r
            },
            {
                let mut r = rows.clone();
                r[0]["resting"]["cloid"] = json!(format!("0x{:032x}", 3));
                r
            },
        ] {
            assert_eq!(
                parse_outcomes(&a, &reply("order", rows)),
                vec![Outcome::Unknown; 4]
            );
        }
        let mut wrong_size = rows.clone();
        wrong_size[2]["filled"]["totalSz"] = json!("0.5");
        assert_eq!(
            parse_outcomes(&a, &reply("order", wrong_size)),
            vec![
                Outcome::Resting(11),
                Outcome::Rejected,
                Outcome::Unknown,
                Outcome::RejectedPause
            ]
        );
        assert_eq!(parse_outcomes(&a, b"{"), vec![Outcome::Unknown; 4]);
        assert_eq!(
            parse_outcomes(&a, br#"{"status":"err","response":"Tick"}"#),
            vec![Outcome::RejectedPause; 4]
        );
        assert_eq!(
            parse_outcomes(&a, br#"{"status":"err","response":"timeout"}"#),
            vec![Outcome::Unknown; 4]
        );
        let cancels: Action = serde_json::from_value(
            json!({"type":"cancel","cancels":[{"a":10107,"o":1},{"a":10107,"o":2}]}),
        )
        .unwrap();
        assert_eq!(
            parse_outcomes(
                &cancels,
                &reply("cancel", json!(["success",{"error":"MissingOrder"}]))
            ),
            vec![Outcome::Canceled, Outcome::Unknown]
        );
        assert_eq!(
            parse_outcomes(&cancels, &reply("order", json!(["success", "success"]))),
            vec![Outcome::Unknown; 2]
        );
    }

    #[tokio::test]
    async fn batch_preflight_rejects_without_polling_transport() {
        let v = Venue::new(Network::Mainnet).unwrap();
        let market = mainnet_fixture();
        let client = v
            .account(&market, "0x1111111111111111111111111111111111111111")
            .unwrap();
        let envelope=serde_json::to_vec(&json!({"action":batch(2),"nonce":1,"signature":{"r":format!("0x{}","1".repeat(64)),"s":format!("0x{}","2".repeat(64)),"v":27},"expiresAfter":1})).unwrap();
        assert_eq!(client.submit(envelope.clone()).await, Outcome::NotSent);
        assert_eq!(client.submit_batch(envelope.clone(), 0).await, vec![]);
        assert_eq!(
            client.submit_batch(envelope.clone(), usize::MAX).await,
            vec![Outcome::NotSent; 8]
        );
        assert_eq!(
            client.submit_batch(envelope, 2).await,
            vec![Outcome::NotSent; 2]
        );
        assert_eq!(
            client.submit_batch(vec![], 8).await,
            vec![Outcome::NotSent; 8]
        );
    }
}
