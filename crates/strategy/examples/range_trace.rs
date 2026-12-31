//! Offline differential test driver. Emit initial and rebuilt ranges, without fills.
use grid_strategy::{candle::Candle, range::RangeState};
use std::io;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (start, bars): (usize, Vec<Candle>) = serde_json::from_reader(io::stdin().lock())?;
    let first = bars.get(..=start).ok_or("missing initial range")?;
    for bar in &bars {
        bar.validate(&bars[0].market, bar.close_ms())?;
    }
    let mut grid = RangeState::build(first)?;
    let mut trace = vec![(start, grid)];
    for i in start + 1..bars.len() {
        if grid.update(bars[..=i].iter())? {
            trace.push((i, grid));
        }
    }
    let trace = trace
        .into_iter()
        .map(|(i, grid)| {
            let prices = grid
                .levels()
                .map(|n| (n, grid.price(n).unwrap()))
                .collect::<Vec<_>>();
            (i, grid, prices)
        })
        .collect::<Vec<_>>();
    serde_json::to_writer(io::stdout().lock(), &trace)?;
    Ok(())
}
