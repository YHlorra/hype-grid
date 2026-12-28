//! Public market data only. Settle the paper ledger exclusively on confirmed closes.
use super::*;
use hype_grid::{
    feed::{self, Tick},
    market::Network,
};
use std::sync::Arc;
use tokio::sync::{mpsc, watch};

pub(super) struct Stream(mpsc::Receiver<Tick>);
impl Stream {
    pub async fn open() -> Result<(Self, Vec<Candle>)> {
        let (tx, mut rx) = mpsc::channel(32);
        tokio::spawn(feed::stream(Network::Mainnet, tx));
        let bars = tokio::time::timeout(Duration::from_secs(45), async {
            while let Some(tick) = rx.recv().await {
                if let Tick::Sync(bars, _) = tick {
                    return Some(bars);
                }
            }
            None
        })
        .await
        .map_err(|_| "no verified market data within 45s")?
        .ok_or("feed ended")?;
        Ok((Self(rx), bars))
    }
    pub async fn follow(
        mut self,
        mut run: Run,
        tx: watch::Sender<Arc<serde_json::Value>>,
    ) -> Result<()> {
        let mut offline = false;
        while let Some(tick) = self.0.recv().await {
            match tick {
                Tick::Book(_) => continue,
                Tick::Offline => {
                    if !offline {
                        let mut v = run.current()?;
                        v["status"] = "行情断线".into();
                        v["reason"] = "保留最后确认的闭合线，等待重新同步".into();
                        tx.send_replace(Arc::new(v));
                        offline = true;
                    }
                }
                Tick::Sync(bars, _) => {
                    let prior = run.seq;
                    run.follow_closes(&bars)?;
                    if offline || run.seq != prior {
                        tx.send_replace(Arc::new(run.current()?));
                    }
                    offline = false;
                }
            }
        }
        Err("paper feed ended".into())
    }
}
impl Run {
    pub fn follow_closes(&mut self, bars: &[Candle]) -> Result<()> {
        let previous = self.engine.paper.ledger.last_close();
        let idx = bars
            .iter()
            .position(|b| b.close_ms() == previous)
            .ok_or("paper history gap; use another --data directory for a fresh run")?;
        if bars[..=idx]
            .iter()
            .rev()
            .zip(self.engine.model.history().iter().rev())
            .any(|(a, b)| a != b)
        {
            return Err("paper history conflict".into());
        }
        self.advance(&bars[idx + 1..])
    }
}
