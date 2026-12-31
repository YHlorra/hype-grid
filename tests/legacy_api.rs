#![cfg(feature = "app")]

// The released root-library client must compile without extra enum arms.
use hype_grid::{
    execution::{Pending, Session},
    ledger::Purpose,
    market::MarketError,
};

fn pending(p: &Pending) -> &str {
    &p.id
}
fn preparing(s: &Session) -> &Option<String> {
    &s.preparing
}
fn expiry(s: &Session) -> &Option<(String, i64)> {
    &s.placement_expiry
}
fn purpose(p: Purpose) {
    use Purpose::*;
    match p {
        Grid | Support | Pair | Remainder => {}
    }
}
fn market(e: MarketError) {
    use MarketError::*;
    match e {
        Metadata | Price | Quantity | Bounds | Book | Notional | Cloid | Ownership => {}
    }
}

#[test]
fn legacy_order_fields_and_enums_preserve_single_order_semantics() {
    use hype_grid::{
        execution::Action,
        market::{QuoteBounds, Side, mainnet_fixture},
    };
    use rust_decimal::dec;
    let id = format!("0x{:032x}", 19);
    let limit = mainnet_fixture()
        .alo_order(
            Side::Buy,
            dec!(60),
            dec!(1),
            &id,
            QuoteBounds {
                min_price: dec!(20),
                max_price: dec!(80),
                best_bid: dec!(61),
                best_ask: dec!(62),
            },
        )
        .unwrap();
    let p = Pending {
        id: id.clone(),
        action: Action::Place(limit),
        nonce: 1,
        deadline: 10,
    };
    assert_eq!(pending(&p), id);
    assert_eq!(p.to_batch().ids, [id]);
    let _: fn(&Session) -> &Option<String> = preparing;
    let _: fn(&Session) -> &Option<(String, i64)> = expiry;
    let role = serde_json::from_str::<Purpose>(r#""Grid""#).unwrap();
    purpose(role);
    assert_eq!(role, Purpose::Grid);
    market(mainnet_fixture().quantity(dec!(-1)).unwrap_err());
}
