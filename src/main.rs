mod live;
mod monitor;
mod paper;
mod server;
mod view;
use hype_grid::{
    BAR_INTERVAL, CHECKPOINT_BARS, WARMUP,
    candle::Candle,
    simulation::{Assumption, Simulation, synthetic},
    store::{AccountLock, Store},
    venue::CANDLE_SNAPSHOT_LIMIT,
};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    env, fs,
    path::PathBuf,
    time::{Duration, Instant},
};
use view::{Frame, SNAPSHOT_WINDOW};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
const DEFAULT_INTERVAL: Duration = Duration::from_secs(5);
const MIN_INTERVAL_MS: u64 = 100;
const MAX_INTERVAL_MS: u64 = 3_600_000;

fn usage() -> String {
    format!(
        "HYPE Grid • HYPE/USDC spot\n  hype-grid [demo | paper | replay <{BAR_INTERVAL}.json>] [--data DIR] [--port PORT] [--interval-ms MS] [--stress] [--once]\n  hype-grid hosted [demo | paper | replay <{BAR_INTERVAL}.json>] [--data DIR] [--port PORT]\n  hype-grid hosted live restart CONFIG\n  hype-grid inspect\n  hype-grid live preview CONFIG\n  hype-grid live approve CONFIG [--monitor PORT]\n  hype-grid live restart CONFIG [--monitor PORT] [--headless]\n\nHosted serves only the read-only API, announces its endpoint as JSON and exits on stdin EOF.\nLive requires explicit local authorization and an isolated agent. For demo and replay no wallet is required. Demo uses synthetic prices. Replay reads a local Hyperliquid candleSnapshot.\n--once finishes without starting the UI. paper and inspect use public market data only."
    )
}

/// The process owner gets only a loopback endpoint and public metadata.
/// A ready listener is not evidence of a verified account or fresh market.
fn announce(host: &str, mode: &str, seq: u64) -> Result<()> {
    use std::io::Write;
    let mut stdout = std::io::stdout().lock();
    let message = serde_json::json!({
        "event":"ready","protocol":1,"version":env!("CARGO_PKG_VERSION"),
        "pid":std::process::id(),"mode":mode,"origin":format!("http://{host}"),
        "ui":false,"api":"/v1/","auth":mode=="live","seq":seq,
    });
    writeln!(stdout, "{message}")?;
    stdout.flush()?;
    Ok(())
}

struct Options {
    hosted: bool,
    dir: PathBuf,
    port: u16,
    interval: Duration,
    once: bool,
    source: Option<PathBuf>,
    scenario: Assumption,
}
impl Options {
    fn parse(mut args: impl Iterator<Item = String>, hosted: bool) -> Result<Self> {
        let mut opt = Self {
            dir: PathBuf::from("runtime"),
            hosted,
            port: if hosted { 0 } else { 8787 },
            interval: DEFAULT_INTERVAL,
            once: false,
            source: None,
            scenario: Assumption::Normal,
        };
        while let Some(flag) = args.next() {
            match flag.as_str() {
                "demo" => (),
                "replay" => opt.source = Some(args.next().ok_or("missing replay file")?.into()),
                "--port" => opt.port = args.next().ok_or("missing port")?.parse()?,
                "--data" => opt.dir = args.next().ok_or("missing data directory")?.into(),
                "--stress" => opt.scenario = Assumption::Stress,
                "--once" if hosted => return Err("hosted does not support --once".into()),
                "--once" => opt.once = true,
                "--interval-ms" => {
                    let ms: u64 = args.next().ok_or("missing interval")?.parse()?;
                    if !(MIN_INTERVAL_MS..=MAX_INTERVAL_MS).contains(&ms) {
                        return Err(format!(
                            "interval must be {MIN_INTERVAL_MS}..{MAX_INTERVAL_MS} ms"
                        )
                        .into());
                    }
                    opt.interval = Duration::from_millis(ms);
                }
                _ => return Err(usage().into()),
            }
        }
        Ok(opt)
    }
}
struct Run {
    _lock: AccountLock,
    store: Store,
    path: PathBuf,
    key: String,
    engine: Simulation,
    seq: u64,
    rows: Option<Vec<Candle>>,
    label: String,
    recent: VecDeque<Frame>,
    warm: Vec<Candle>,
}
impl Run {
    fn load(opt: &Options, public: Option<Vec<Candle>>) -> Result<Self> {
        let paper = public.is_some();
        let (rows, key, label) = if let Some(bars) = public {
            if opt.source.is_some() {
                return Err("paper cannot use a replay file".into());
            }
            (Some(bars), "paper".into(), "@107 · 主网闭合线")
        } else if let Some(path) = &opt.source {
            let bytes = fs::read(path)?;
            let rows: Vec<Candle> = serde_json::from_slice(&bytes)?;
            if !(CHECKPOINT_BARS..=CANDLE_SNAPSHOT_LIMIT).contains(&rows.len()) {
                return Err(format!(
                    "expected {CHECKPOINT_BARS}..{CANDLE_SNAPSHOT_LIMIT} closed candles"
                )
                .into());
            }
            let now = i64::try_from(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_millis(),
            )?;
            for (i, b) in rows.iter().enumerate() {
                b.validate("@107", now)?;
                if i > 0 && rows[i - 1].close_ms() != b.start {
                    return Err("non-contiguous replay".into());
                }
            }
            (
                Some(rows),
                format!("{:x}", Sha256::digest(bytes)),
                "@107 · 历史回放",
            )
        } else {
            (None, "demo".into(), "@107 · 合成行情")
        };
        let key = format!("{key}-{:?}-v3", opt.scenario);
        fs::create_dir_all(&opt.dir)?;
        let dir = fs::canonicalize(&opt.dir)?;
        let lock = AccountLock::acquire(&dir, "simulation", &key)?;
        let store = Store::open(&dir.join(format!("{key}.sqlite")), &key)?;
        let warm = (0..WARMUP)
            .map(|i| {
                rows.as_ref()
                    .map_or_else(|| synthetic(i as u64), |r| r[i].clone())
            })
            .collect::<Vec<_>>();
        let (seq, engine) = if let Some(record) = store.latest()? {
            let engine = Simulation::restore(&record.state)?;
            if engine.paper.ledger.last_close() != record.at
                || engine.paper.scenario != opt.scenario
            {
                return Err("checkpoint scope mismatch".into());
            }
            (record.seq, engine)
        } else {
            let mut engine = Simulation::demo(opt.scenario);
            for bar in &warm {
                engine.advance(bar.clone())?;
            }
            (0, engine)
        };
        let recent = frames(store.history(seq + 1, SNAPSHOT_WINDOW)?)?;
        // Never prepend a later session's warmup to an earlier decision.
        let warm = if paper && seq > 0 { vec![] } else { warm };
        Ok(Self {
            _lock: lock,
            store,
            path: dir.join(format!("{key}.sqlite")),
            key,
            engine,
            seq,
            rows,
            label: label.to_owned(),
            recent: recent.into(),
            warm,
        })
    }
    fn step(&mut self, count: usize) -> Result<bool> {
        let start = WARMUP + self.seq as usize;
        let rows: Vec<_> = match &self.rows {
            Some(rows) => rows.iter().skip(start).take(count).cloned().collect(),
            None => (start..start + count)
                .map(|i| synthetic(i as u64))
                .collect(),
        };
        if rows.is_empty() {
            return Ok(false);
        }
        self.advance(&rows)?;
        Ok(true)
    }
    fn advance(&mut self, bars: &[Candle]) -> Result<()> {
        for chunk in bars.chunks(Store::MAX_SNAPSHOT_BATCH) {
            let mut batch = Vec::with_capacity(chunk.len());
            for bar in chunk {
                let changes = self
                    .engine
                    .advance(bar.clone())?
                    .ok_or("unexpected warmup or duplicate")?;
                let mut frame = Frame::project(
                    &self.engine,
                    &changes,
                    self.seq + batch.len() as u64 + 1,
                    &self.label,
                )?;
                if self.key.starts_with("paper-") {
                    frame.mode = "paper".into();
                }
                batch.push(serde_json::to_vec(&frame)?);
                if self.recent.len() == SNAPSHOT_WINDOW {
                    self.recent.pop_front();
                }
                self.recent.push_back(frame);
            }
            self.seq = self.store.commit_snapshots(
                self.seq,
                self.engine.paper.ledger.last_close(),
                "close",
                &self.engine.save()?,
                &batch.iter().map(Vec::as_slice).collect::<Vec<_>>(),
            )?;
        }
        Ok(())
    }
    fn current(&mut self) -> Result<serde_json::Value> {
        view::snapshot(self.recent.make_contiguous(), &self.warm)
            .ok_or_else(|| "no decisions".into())
    }
}
fn frames(rows: Vec<(u64, Vec<u8>)>) -> Result<Vec<Frame>> {
    rows.into_iter()
        .map(|(seq, raw)| {
            let f: Frame = serde_json::from_slice(&raw)?;
            if f.summary.seq != seq {
                return Err("snapshot sequence mismatch".into());
            }
            Ok(f)
        })
        .collect()
}
#[tokio::main(worker_threads = 2)]
async fn main() -> Result<()> {
    let start = Instant::now();
    let mut args = env::args().skip(1).peekable();
    let hosted = args.next_if(|a| a == "hosted").is_some();
    match args.peek().map(String::as_str) {
        Some("--help" | "-h") => {
            println!("{}", usage());
            return Ok(());
        }
        Some("live") => {
            args.next();
            return live::launch(args, hosted).await;
        }
        Some("inspect") if !hosted => {
            use hype_grid::{market::Network, venue::Venue};
            let venue = Venue::new(Network::Mainnet)?;
            let market = venue.market().await?;
            let clock = venue.clock().await?;
            let bars = venue.candles(&market, CHECKPOINT_BARS, &clock).await?;
            let book = venue.book(&market, &clock).await?;
            println!(
                "{} asset={} bars={} bid={} ask={} time={}",
                market.coin,
                market.asset,
                bars.len(),
                book.bid,
                book.ask,
                book.time
            );
            return Ok(());
        }
        _ => (),
    }
    let paper = args.next_if(|arg| arg == "paper").is_some();
    let opt = Options::parse(args, hosted)?;
    if hosted {
        // Do not leave an orphan on EOF, including while paper is waiting for
        // its initial market snapshot. Live has its own in-flight write barrier.
        let eof = live::detach_on_eof(std::io::stdin());
        tokio::select! {
            biased;
            _ = eof => Ok(()),
            result = run_simulation(opt,paper,start) => result,
        }
    } else {
        run_simulation(opt, paper, start).await
    }
}

async fn run_simulation(opt: Options, paper: bool, start: Instant) -> Result<()> {
    let (stream, bars) = if paper {
        if opt.source.is_some() || opt.interval != DEFAULT_INTERVAL {
            return Err(format!("paper uses public {BAR_INTERVAL} closes only").into());
        }
        let (stream, bars) = paper::Stream::open().await?;
        (Some(stream), Some(bars))
    } else {
        (None, None)
    };
    let mut run = Run::load(&opt, bars)?;
    let initial = if paper && run.seq > 0 {
        let bars = run.rows.take().ok_or("missing public candles")?;
        run.follow_closes(&bars)?;
        run.seq as usize
    } else if opt.once || paper {
        run.rows.as_ref().map_or(144, |r| r.len() - WARMUP)
    } else if run.rows.is_some() {
        1
    } else {
        48
    };
    if run.seq < initial as u64 {
        run.step(initial - run.seq as usize)?;
    }
    if opt.once {
        println!("{}", run.current()?);
        return Ok(());
    }
    server::serve(run, opt, start, stream).await
}
