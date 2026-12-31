#![cfg(feature = "app")]
#![allow(unused_imports)]

// Imports and a call copied from the released root-library client.
use hype_grid::{
    authority::Binding,
    bridge::Signer,
    candle::Candle,
    crash::Trigger,
    execution::{Pending, Session},
    ledger::{Due, Fill, Ledger, Order, Purpose, Risk, Token},
    market::Market,
    planner::Book,
    signal::Model,
    simulation::synthetic,
    store::Store,
    venue::{Fees, OpenOrder, OrderId, OrderState, OrderStatus, Outcome, Snapshot, VenueError},
};

fn settle(s: &mut Session, p: &Pending, o: Outcome) -> Result<(), Risk> {
    s.outcome(p, o)
}

#[test]
fn legacy_due_keeps_its_public_category_and_json_layout() {
    let _: fn(&mut Session, &Pending, Outcome) -> Result<(), Risk> = settle;
    let raw = serde_json::json!({"side":"buy","price":"60","qty":"1","time":1,"purpose":"Grid"});
    let due: Due = serde_json::from_value(raw.clone()).unwrap();
    assert_eq!(due.purpose, Purpose::Grid);
    assert_eq!(serde_json::to_value(due).unwrap(), raw);
}
