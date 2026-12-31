//! Read-only projections for clients of the original Flexible order format.
//! The released ledger::Purpose is a closed four-variant enum. The historical
//! V3 enum cannot be added to it without breaking exhaustive matches.
use crate::ledger::{Order, Purpose as Category, QuotePurpose};
use grid_engine::carry;
use rust_decimal::Decimal;
use serde::Deserialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub enum Purpose {
    Grid,
    Support,
    Pair,
    Remainder,
    Range { built: i64, level: i8 },
    Carry { built: i64, level: i8, dip: Decimal },
}

impl From<&Order> for Purpose {
    fn from(order: &Order) -> Self {
        match order.quote_purpose() {
            QuotePurpose::Classic(category) => match category {
                Category::Grid => Self::Grid,
                Category::Support => Self::Support,
                Category::Pair => Self::Pair,
                Category::Remainder => Self::Remainder,
            },
            QuotePurpose::Range { built, level } => Self::Range { built, level },
            QuotePurpose::Carry {
                built, level, dip, ..
            } => Self::Carry { built, level, dip },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Bids {
    Anchored,
    Flexible,
    Ladder,
}

// Never present an unknown pricing rule as a known one.
impl TryFrom<carry::Bids> for Bids {
    type Error = carry::Bids;
    fn try_from(value: carry::Bids) -> Result<Self, Self::Error> {
        match value {
            carry::Bids::Anchored => Ok(Self::Anchored),
            carry::Bids::Flexible => Ok(Self::Flexible),
            carry::Bids::Ladder => Ok(Self::Ladder),
            other => Err(other),
        }
    }
}
