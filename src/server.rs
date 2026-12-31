//! Process lifecycle and simulation advancement. HTTP has only a read handle.
use super::{Options, Result, Run};
use hype_grid::{market::Network, store::SnapshotReader};
use std::{sync::Arc, time::Instant};
use tokio::sync::watch;
pub(super) async fn serve(
    mut run: Run,
    opt: Options,
    start: Instant,
    stream: Option<crate::paper::Stream>,
) -> Result<()> {
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, opt.port)).await?;
    let host = listener.local_addr()?.to_string();
    let (tx, latest) = watch::channel(Arc::new(run.current()?));
    // Run::load already verified the entire ledger. Serve only public rows,
    // checking their individual digests on each read.
    let reader = SnapshotReader::open(&run.path, &run.key)?;
    let api = grid_api::simulation(
        listener,
        reader,
        run.warm.clone(),
        latest,
        stream.as_ref().map(|_| (Network::Mainnet, "@107".into())),
        opt.hosted,
    )?;
    let mode = if stream.is_some() {
        "paper"
    } else {
        "simulation"
    };
    if opt.hosted {
        grid_api::hosted::announce(&host, mode, run.seq)?;
    } else {
        println!(
            "HYPE Grid | {mode} | http://{host}/ | seq={} | ready_ms={:.2}",
            run.seq,
            start.elapsed().as_secs_f64() * 1000.
        );
    }
    let runner = async move {
        if let Some(stream) = stream {
            return stream.follow(run, tx).await;
        }
        loop {
            tokio::time::sleep(opt.interval).await;
            let update = tokio::task::spawn_blocking(move || -> Result<_> {
                let changed = run.step(1)?;
                let snapshot = if changed { Some(run.current()?) } else { None };
                Ok((run, snapshot))
            })
            .await??;
            run = update.0;
            if let Some(v) = update.1 {
                tx.send_replace(Arc::new(v));
            } else {
                return std::future::pending::<Result<()>>().await;
            }
        }
    };
    tokio::select! {
        r=api=>r?,
        r=runner=>r?,
        r=tokio::signal::ctrl_c()=>r?,
    }
    Ok(())
}
