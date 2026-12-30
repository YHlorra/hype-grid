use super::*;
use crate::hex_id;

/// An acknowledgement never substitutes for individual fills or a terminal status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub enum Outcome {
    Resting(u64),
    Filled(u64),
    Canceled,
    /// Post-only would cross. Re-evaluate against a fresh book.
    Rejected,
    /// Definite rejection requiring operator review before any new orders.
    RejectedPause,
    /// Local preflight failed. No HTTP transport was polled.
    NotSent,
    /// Keep the reservation and reconcile by cloid/oid. Never resubmit.
    Unknown,
}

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
        orders: [Order; 1],
        grouping: String,
    },
    Cancel {
        cancels: [Cancel; 1],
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
    fn validate(&self, m: &Market) -> Result<()> {
        match self {
            Self::Order {
                orders: [o],
                grouping,
            } => {
                let price = positive(&json!(o.p))?;
                let size = positive(&json!(o.s))?;
                let side = if o.b { Side::Buy } else { Side::Sell };
                if grouping != "na"
                    || o.a != m.asset
                    || o.r
                    || o.t.limit.tif != "Alo"
                    || !hex_id(&o.c, 32)
                    || price.normalize().to_string() != o.p
                    || size.normalize().to_string() != o.s
                    || m.price(side, price) != Ok(price)
                    || m.quantity(size) != Ok(size)
                    || price
                        .checked_mul(size)
                        .is_none_or(|n| n < crate::ledger::MIN_ORDER)
                {
                    return Err(Data);
                }
            }
            Self::Cancel { cancels: [c] } if c.a == m.asset && c.o != 0 => (),
            _ => return Err(Data),
        }
        Ok(())
    }
}

impl AccountClient<'_> {
    /// Caller must persist Unknown before dispatch and separately enforce authorization,
    /// signer/account binding, nonce uniqueness, budget, ownership and expiry.
    pub async fn submit(&self, signed: Vec<u8>) -> Outcome {
        if signed.len() > 16_384 {
            return Outcome::NotSent;
        }
        let Ok(body) = serde_json::from_slice::<Envelope>(&signed) else {
            return Outcome::NotSent;
        };
        let sig = &body.signature;
        if body.nonce == 0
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
            return Outcome::NotSent;
        }
        let ceiling = if matches!(body.action, Action::Cancel { .. }) {
            1200
        } else {
            1000
        };
        if reserve(1, ceiling).is_err() {
            return Outcome::NotSent;
        }
        match self.venue.post("/exchange", signed).await {
            Ok(bytes) => {
                let outcome = parse_outcome(&body.action, &bytes);
                if outcome == Outcome::Unknown {
                    eprintln!("exchange receipt unrecognized; verifying order identity");
                }
                outcome
            }
            Err(reason) => {
                eprintln!("exchange submission uncertain: {reason}");
                Outcome::Unknown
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
    statuses: [Status; 1],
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
fn parse_outcome(action: &Action, bytes: &[u8]) -> Outcome {
    let Ok(reply) = serde_json::from_slice::<Reply>(bytes) else {
        return Outcome::Unknown;
    };
    if reply.status != "ok" {
        return Outcome::Unknown;
    }
    let [status] = reply.response.data.statuses;
    match (action, reply.response.kind.as_str()) {
        (Action::Order { orders: [o], .. }, "order") => {
            let matches = |oid: u64, c: &Option<String>| {
                oid != 0 && c.as_ref().is_none_or(|s| s.eq_ignore_ascii_case(&o.c))
            };
            match status {
                Status::Resting { oid, cloid } if matches(oid, &cloid) => Outcome::Resting(oid),
                Status::Filled {
                    oid,
                    cloid,
                    size,
                    price,
                } if matches(oid, &cloid)
                    && positive(&json!(price)).is_ok()
                    && positive(&json!(size)).is_ok_and(|n| D::from_str_exact(&o.s) == Ok(n)) =>
                {
                    Outcome::Filled(oid)
                }
                Status::Error(e) => rejection(&e),
                _ => Outcome::Unknown,
            }
        }
        (Action::Cancel { .. }, "cancel") if matches!(status, Status::Success) => Outcome::Canceled,
        _ => Outcome::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::market::mainnet_fixture;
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
}
