use hype_grid::flexible::{Bids, Purpose};
use hype_grid::ledger::Order;
use rust_decimal::dec;
use serde_json::json;

// Preserve the original Flexible field pattern and exhaustive selection.
fn read(p: Purpose) {
    if let Purpose::Carry { built, level, dip } = p {
        assert_eq!((built, level, dip), (100, -3, dec!(0)));
    } else {
        panic!("expected Carry")
    }
}
fn label(b: Bids) -> &'static str {
    use Bids::*;
    match b {
        Anchored => "anchored",
        Flexible => "flexible",
        Ladder => "ladder",
    }
}

#[test]
fn flexible_reader_preserves_old_patterns_without_losing_new_checkpoint_details() {
    for extra in [false, true] {
        let mut wire = json!({"id":"test","oid":1,"side":"buy","price":"60","qty":"1","filled":"0",
          "phase":"Open","purpose":{"Carry":{"built":100,"level":-3,"dip":"0"}},"created":101,"lots":[],"terminal":null});
        if extra {
            wire["purpose"]["Carry"]["extra"] = json!(true);
        }
        let o: Order = serde_json::from_value(wire.clone()).unwrap();
        read(Purpose::from(&o));
        read(serde_json::from_value(wire["purpose"].clone()).unwrap());
        assert_eq!(o.purpose, hype_grid::ledger::Purpose::Grid);
        assert_eq!(serde_json::to_value(o).unwrap(), wire);
    }
    assert_eq!(
        label(serde_json::from_str(r#""flexible""#).unwrap()),
        "flexible"
    );
    assert!(Bids::try_from(grid_engine::carry::Bids::Continuous).is_err());
}
