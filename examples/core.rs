//! Run with `cargo run --no-default-features --example core`.
use hype_grid::{WARMUP, candle::DataError, signal::Model, simulation::synthetic};

fn main() -> Result<(), DataError> {
    let market = "@107";
    let mut model = Model::new(market);
    let bars: Vec<_> = (0..=WARMUP as u64).map(synthetic).collect();
    for bar in &bars[..WARMUP] {
        // The offline clock advances to the end of each simulated candle.
        let signal = model.push(bar.clone(), bar.close_ms())?;
        assert!(signal.is_none());
    }
    let last = &bars[WARMUP];
    let signal = model
        .push(last.clone(), last.close_ms())?
        .ok_or(DataError::Warmup)?;
    println!(
        "{} close={} step={:.2}% stage={:?}",
        signal.market,
        signal.close,
        signal.step * 100.0,
        signal.stage
    );

    // Restore from the checkpoint and the same trusted window of closed bars.
    let mut restored = Model::restore(market, &model.checkpoint()?, &bars, last.close_ms())?;
    let next = synthetic(bars.len() as u64);
    let now = next.close_ms();
    assert_eq!(restored.push(next.clone(), now)?, model.push(next, now)?);
    println!("checkpoint verified at {now}");
    Ok(())
}
