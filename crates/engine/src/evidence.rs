//! Typed evidence consumed by the engine. No HTTP, wire parsing or request retries.
use crate::{ledger::Account, market::Side};
use rust_decimal::Decimal as D;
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum VenueError {
    #[error("venue unavailable or request timed out")]
    Transport,
    #[error("venue rate limit or local weight budget exhausted")]
    RateLimit,
    #[error("invalid or conflicting venue data")]
    Data,
    #[error("wrong spot market, network or precision")]
    Market,
    #[error("unsafe exchange time, stale data or special status")]
    Clock,
    #[error("invalid trading address or unverified standard account")]
    Account,
    #[error("unknown or mismatched order")]
    UnknownOrder,
    #[error("exchange explicitly reports missing order")]
    MissingOrder,
    #[error("incomplete history or lost fill anchor")]
    Gap,
    #[error("unexpected taker execution for a maker order")]
    Crossed,
}
