use hype_grid::{BAR_MS, WARMUP, candle::Candle};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{error::Error, fs};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sample {
    pub day: String,
    start: i64,
    bars: String,
    pub oracle: String,
}

pub fn samples() -> [Sample; 3] {
    let rows: [Sample; 3] = serde_json::from_str(include_str!("../reference.json"))
        .expect("invalid reference manifest");
    for row in &rows {
        assert!(row.day.bytes().all(|b| b.is_ascii_digit() || b == b'-'));
        for hash in [&row.bars, &row.oracle] {
            assert!(hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()));
        }
    }
    rows
}

pub fn verified(name: &str, expected: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    let raw = fs::read(format!(".research-cache/{name}.json"))?;
    assert_eq!(format!("{:x}", Sha256::digest(&raw)), expected, "{name}");
    Ok(raw)
}

impl Sample {
    pub fn candles(&self) -> Result<Vec<Candle>, Box<dyn Error>> {
        let bars: Vec<Candle> = serde_json::from_slice(&verified(&self.day, &self.bars)?)?;
        assert_eq!(bars.len(), WARMUP + 48);
        for (i, bar) in bars.iter().enumerate() {
            assert_eq!(bar.start, self.start + (i as i64 - WARMUP as i64) * BAR_MS);
            bar.validate("@107", bar.start + BAR_MS)?;
        }
        println!("{} sha256={}", self.day, self.bars);
        Ok(bars)
    }
}
