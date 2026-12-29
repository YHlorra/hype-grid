//! One bounded, public-only mainnet check. No credentials or local state.
#[cfg(feature = "app")]
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    use hype_grid::{
        BAR_MS,
        feed::{INITIAL_BARS, Tick, stream},
        market::Network,
    };
    use std::time::Duration;
    use tokio::{sync::mpsc, time::timeout};

    let (tx, mut rx) = mpsc::channel(8);
    let check = async {
        let Some(Tick::Offline) = rx.recv().await else {
            return Err("missing offline barrier");
        };
        let Some(Tick::Sync(bars, high)) = rx.recv().await else {
            return Err("initial sync failed");
        };
        if bars.len() != INITIAL_BARS || bars.iter().any(|b| b.market != "@107") {
            return Err("unexpected history");
        }
        let close = bars.last().ok_or("empty history")?.close_ms();
        if high / BAR_MS * BAR_MS != close {
            return Err("exchange time does not match the latest close");
        }
        println!("sync count={} close_ms={close} high_ms={high}", bars.len());
        let mut previous = close - 1;
        for _ in 0..3 {
            let Some(Tick::Book(book)) = rx.recv().await else {
                return Err("feed interrupted");
            };
            if book.time <= previous || close != book.time / BAR_MS * BAR_MS || book.bid >= book.ask
            {
                return Err("unexpected book");
            }
            println!("book time={} bid={} ask={}", book.time, book.bid, book.ask);
            previous = book.time;
        }
        Ok(())
    };
    timeout(Duration::from_secs(40), async {
        tokio::select! {
            _ = stream(Network::Mainnet, tx) => Err("stream exited"),
            result = check => result,
        }
    })
    .await??;
    Ok(())
}

#[cfg(not(feature = "app"))]
fn main() {
    eprintln!("feed_probe requires --features app");
}
