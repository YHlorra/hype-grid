//! Strict local experiment. Requires the three research captures and independent oracle files.
use hype_grid::{
    BAR_MS, WARMUP,
    candle::{Candle, DataError},
    signal::{Model, Signal},
};
use rust_decimal::prelude::ToPrimitive;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, fs};

fn numeric(x: f64) -> Value {
    if x.fract() == 0. {
        json!(x as i64)
    } else {
        json!(x)
    }
}
fn reference_view(m: &Model, s: &Signal) -> Value {
    let c = if s.established { s.center } else { 0. };
    let step = if s.established { s.step } else { 0. };
    let values = json!([
        1,
        s.market,
        "H",
        s.close_ms,
        numeric(c),
        numeric(step),
        s.trend,
        s.quiet,
        s.side,
        s.stage,
        s.reason,
        numeric(s.edge),
        s.since,
        s.safe,
        s.guard_quiet
    ]);
    let prices: Vec<_> = m
        .history()
        .iter()
        .map(|b| [b.open, b.high, b.low, b.close].map(|p| p.to_f64().unwrap()))
        .collect();
    let encoded = serde_json::to_vec(&(values, prices)).unwrap();
    let checksum = format!("{:x}", Sha256::digest(encoded));
    let mut state = json!({"version":1,"market":s.market,"rule":"H","closeMs":s.close_ms,"center":c,"step":step,"trend":s.trend,"quiet":s.quiet,"side":s.side,"stage":s.stage,"reason":s.reason,"edge":s.edge,"since":s.since,"safe":s.safe,"guardQuiet":s.guard_quiet,"checksum":checksum});
    if !s.established {
        state["center"] = json!(0);
        state["step"] = json!(0);
    }
    if s.side == 0 || !s.established {
        state["edge"] = json!(0);
    }
    json!({"market":s.market,"rule":"H","closeMs":s.close_ms,"close":s.close.to_f64(),"center":s.center,"step":s.step,"trend":s.trend,"side":s.side,"stage":s.stage,"reason":s.reason,"rebuild":s.rebuild,"dipRelease":s.dip_release,"atrPct":s.atr_pct,"bbLower":s.bb_lower,"bbUpper":s.bb_upper,"er":s.er,"bids":s.bids.map(|p|p.to_f64()),"asks":s.asks.map(|p|p.to_f64()),"state":state})
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut timestamps = BTreeSet::new();
    let mut checks = 0;
    let mut decisions = 0;
    for (date, hash) in [
        (
            "2026-10-09",
            "dfe1efc9175b0d62144b06bdb0d7eeb8da4eec61a4e87afa2f65aad208baddad",
        ),
        (
            "2026-10-29",
            "fe76925b162fdc38f8c259683602bcc8c0e0145b206c6ce731cfe1f598205e83",
        ),
        (
            "2026-11-14",
            "057f68d1e11afa64e6a184df25e1ade68546e47d59cd62f54f6b8cca6888aaa5",
        ),
    ] {
        let raw = fs::read(format!(".research-cache/{date}.json"))?;
        assert_eq!(format!("{:x}", Sha256::digest(&raw)), hash);
        let bars: Vec<Candle> = serde_json::from_slice(&raw)?;
        let expected: Vec<Value> =
            serde_json::from_slice(&fs::read(format!(".research-cache/oracle-{date}.json"))?)?;
        assert_eq!((bars.len(), expected.len()), (732, 48));
        let mut model = Model::new("@107");
        let (mut down, mut up, mut releases, mut rebuilds) = (0, 0, 0, 0);
        for (i, b) in bars.iter().enumerate() {
            assert!(timestamps.insert(b.start));
            let output = model.push(b.clone(), b.close_ms())?;
            if i < WARMUP {
                assert!(output.is_none());
                continue;
            }
            let s = output.unwrap();
            let n = i - WARMUP + 1;
            let actual = reference_view(&model, &s);
            for (field, value) in expected[n - 1].as_object().unwrap() {
                assert_eq!(&actual[field], value, "{date} #{n} {field}");
            }
            assert_eq!(actual, expected[n - 1]);
            decisions += 1;
            down += usize::from(s.side < 0);
            up += usize::from(s.side > 0);
            releases += usize::from(s.dip_release);
            rebuilds += usize::from(s.rebuild);
            if n == 24 || n == 48 {
                let bytes = model.checkpoint()?;
                let window = &bars[i - WARMUP..=i];
                let mut resumed = Model::restore("@107", &bytes, window, b.close_ms())?;
                assert_eq!(resumed, model);
                assert_eq!(resumed.push(b.clone(), b.close_ms())?, Some(s));
                assert_eq!(resumed.checkpoint()?, bytes);
                let mut uninterrupted = model.clone();
                for next in &bars[i + 1..] {
                    assert_eq!(
                        resumed.push(next.clone(), next.close_ms())?,
                        uninterrupted.push(next.clone(), next.close_ms())?
                    );
                }
                assert_eq!(resumed, uninterrupted);
                let mut revised = window.to_vec();
                revised[0].volume += rust_decimal::Decimal::ONE;
                assert_eq!(
                    Model::restore("@107", &bytes, &revised, b.close_ms()),
                    Err(DataError::Checkpoint)
                );
                let mut corrupted: Value = serde_json::from_slice(&bytes)?;
                corrupted["version"] = json!(3);
                assert_eq!(
                    Model::restore(
                        "@107",
                        &serde_json::to_vec(&corrupted)?,
                        window,
                        b.close_ms()
                    ),
                    Err(DataError::Checkpoint)
                );
                assert_eq!(
                    Model::restore("@107", &bytes, window, b.close_ms() + 145 * BAR_MS),
                    Err(DataError::Gap)
                );
                checks += 1;
            }
        }
        if date == "2026-11-14" {
            assert!(down > 0);
        }
        println!(
            "{date} matches=48 up={up} down={down} rebuilds={rebuilds} dip_releases={releases}"
        );
    }
    assert_eq!((timestamps.len(), decisions, checks), (2196, 144, 6));
    println!(
        "unique_bars={} decisions={decisions} restarts={checks}",
        timestamps.len()
    );
    Ok(())
}
