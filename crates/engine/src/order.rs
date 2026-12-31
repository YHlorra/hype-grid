//! Immutable order intent and exchange fill vocabulary shared by
//! the planner, reservation checks and range state.
use crate::market::Side;
use rust_decimal::Decimal as D;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Risk {
    #[error("invalid budget, inventory or limits")]
    Limits,
    #[error("unknown or inconsistent exchange facts")]
    Facts,
    #[error("duplicate identifier or contradictory event")]
    Conflict,
    #[error("order ownership not proven")]
    Ownership,
    #[error("unresolved order outcome")]
    Uncertain,
    #[error("protection blocks this order")]
    Protected,
    #[error("insufficient cash or inventory")]
    Funds,
    #[error("invalid price, size, notional or book")]
    Quote,
    #[error("invalid execution amount or fee")]
    Fill,
    #[error("sell price below lot floor")]
    Cost,
    #[error("outdated signal or book")]
    Stale,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Purpose {
    Grid,
    Support,
    Pair,
    Remainder,
}

/// A grid level is execution metadata, not another public order category.
/// The externally tagged variants are also the original checkpoint format.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum QuotePurpose {
    Range {
        built: i64,
        level: i8,
    },
    Carry {
        built: i64,
        level: i8,
        dip: D,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        extra: bool,
    },
    #[serde(untagged)]
    Classic(Purpose),
}
impl From<Purpose> for QuotePurpose {
    fn from(p: Purpose) -> Self {
        Self::Classic(p)
    }
}
impl TryFrom<QuotePurpose> for Purpose {
    type Error = Risk;
    fn try_from(q: QuotePurpose) -> Result<Self, Risk> {
        match q {
            QuotePurpose::Classic(p) => Ok(p),
            _ => Err(Risk::Protected),
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Token {
    HYPE,
    USDC,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fill {
    pub oid: u64,
    pub tid: u64,
    pub time: i64,
    pub side: Side,
    pub price: D,
    pub qty: D,
    pub fee: D,
    pub token: Token,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Due<P = Purpose> {
    pub side: Side,
    pub price: D,
    pub qty: D,
    pub time: i64,
    pub purpose: P,
}

pub type Target = Due<QuotePurpose>;
impl<P> Due<P> {
    pub(crate) fn map_purpose<T>(self, purpose: T) -> Due<T> {
        Due {
            side: self.side,
            qty: self.qty,
            price: self.price,
            time: self.time,
            purpose,
        }
    }
}
impl From<Due> for Target {
    fn from(d: Due) -> Self {
        let p = d.purpose;
        d.map_purpose(p.into())
    }
}
