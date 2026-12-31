//! Readiness and parent-pipe lifetime for both hosted modes.
use crate::Result;
use std::io;
use tokio::sync::oneshot;

/// The process owner gets only a loopback endpoint and public metadata.
/// A ready listener is not evidence of a verified account or fresh market.
pub fn announce(host: &str, mode: &str, seq: u64) -> Result<()> {
    use std::io::Write;
    let mut stdout = std::io::stdout().lock();
    let message = serde_json::json!({
        "event":"ready","protocol":1,"version":env!("CARGO_PKG_VERSION"),
        "pid":std::process::id(),"mode":mode,"origin":format!("http://{host}"),
        "ui":false,"api":"/v1/","auth":mode=="live","seq":seq,
        "capabilities":{"policy":true,"maxBatchOrders":grid_engine::market::MAX_BATCH_ORDERS},
    });
    writeln!(stdout, "{message}")?;
    stdout.flush()?;
    Ok(())
}

pub fn detach_on_eof(mut input: impl io::Read + Send + 'static) -> oneshot::Receiver<()> {
    let (tx, rx) = oneshot::channel();
    std::thread::spawn(move || {
        // The pipe only controls lifetime. Never decode or execute its contents.
        let mut buffer = [0; 1024];
        while let Ok(1..) = input.read(&mut buffer) {}
        let _ = tx.send(());
    });
    rx
}
