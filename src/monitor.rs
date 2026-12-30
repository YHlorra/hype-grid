//! Authenticated view of committed public projections. No access to private checkpoints or execution.
use crate::{
    Result,
    server::{self, Page},
    view::{self, Frame, SNAPSHOT_WINDOW, Summary},
};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use hype_grid::{
    authority::Intent, candle::Candle, execution::Session, ledger::Account, market::Network,
    signal::Model, store::SnapshotReader,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, IsTerminal, Write},
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::{oneshot, watch};
use tokio_stream::{StreamExt, wrappers::WatchStream};

#[derive(Serialize, Deserialize)]
struct Image {
    frame: Frame,
    candles: Vec<Candle>,
}

#[derive(Serialize, Deserialize)]
struct Record {
    summary: Summary,
    health: Value,
    anchor: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    image: Option<Image>,
}

#[derive(Deserialize)]
struct Row {
    archive: Option<Record>,
}

#[derive(Clone, Copy, Default)]
pub struct Archive(Option<([u8; 32], u64)>);

struct CachedSnapshot {
    seq: u64,
    version: i64,
    bytes: Bytes,
}

struct ReaderState {
    db: SnapshotReader,
    snapshot: Option<CachedSnapshot>,
}

#[derive(Clone)]
struct Reader {
    latest: watch::Receiver<u64>,
    db: Arc<std::sync::Mutex<ReaderState>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Point {
    seq: Option<u64>,
    close: Option<i64>,
}

pub struct Monitor {
    tx: watch::Sender<u64>,
    _stop: oneshot::Sender<()>,
    _password: PasswordFile,
    _discovery: DiscoveryFile,
}

struct PasswordFile(PathBuf);
impl PasswordFile {
    fn create(path: PathBuf, password: &str) -> io::Result<Self> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&path)?;
        let guard = Self(path);
        file.write_all(password.as_bytes())?;
        Ok(guard)
    }
}
impl Drop for PasswordFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

struct DiscoveryFile {
    host: String,
    path: PathBuf,
    contents: Vec<u8>,
}

impl DiscoveryFile {
    fn create(root: &Path, host: &str, password: &PasswordFile) -> Result<Self> {
        let contents = serde_json::to_vec(&json!({
            "mode": "live",
            "pid": std::process::id(),
            "host": host,
            "keyFile": password.0.file_name().and_then(|name| name.to_str())
                .ok_or("monitor password filename unavailable")?,
            "startedAt": u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis())?,
        }))?;
        let temporary = PasswordFile::create(
            root.join(format!("monitor-{}.tmp", random_hex()?)),
            std::str::from_utf8(&contents)?,
        )?;
        let path = root.join("monitor.json");
        fs::rename(&temporary.0, &path)?;
        Ok(Self {
            path,
            contents,
            host: host.to_owned(),
        })
    }
}

impl Drop for DiscoveryFile {
    fn drop(&mut self) {
        if fs::read(&self.path).is_ok_and(|contents| contents == self.contents) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn random_hex() -> Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| "monitor entropy unavailable")?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}

fn credentials(root: &Path) -> Result<(PasswordFile, [u8; 32])> {
    let password = random_hex()?;
    let digest = password_digest(&password)?;
    let path = root.join(format!("monitor-{}.key", random_hex()?));
    Ok((PasswordFile::create(path, &password)?, digest))
}

impl Monitor {
    pub fn host(&self) -> &str {
        &self._discovery.host
    }
    pub fn committed(&self, seq: u64) {
        self.tx.send_replace(seq);
    }
}

impl Archive {
    /// Add only public data to this commit. The writer aborts on any commit error.
    pub fn encode(
        &mut self,
        mut status_row: Value,
        seq: u64,
        run: &Session,
        model: &Model,
        account: Option<&Account>,
        now: i64,
    ) -> Result<Vec<u8>> {
        let Some(signal) = model.signal() else {
            return Ok(serde_json::to_vec(&status_row)?);
        };
        let bar = model.history().back().ok_or("missing archive candle")?;
        let candles = model
            .history()
            .iter()
            .skip(model.history().len().saturating_sub(SNAPSHOT_WINDOW))
            .cloned()
            .collect();
        let ledger = &run.ledger;
        let available = account.and_then(|a| ledger.available(a).ok());
        let pending = ledger.active().filter(|o| o.pending()).count();
        let intent = run.authority.intent();
        let status = match intent {
            Intent::Stopped => "已停止",
            Intent::Paused => "已暂停",
            _ if run.alarm.is_some() => "运行告警",
            _ if ledger.halted() => "急跌保护",
            _ if !run.withdrawals.is_empty() => "等待撤单确认",
            _ if pending != 0 || available.is_none() => "等待核账",
            _ if signal.side < 0 => "下跌保护",
            _ if signal.side > 0 => "上涨保护",
            _ if available.is_some_and(|v| v.gap > rust_decimal::Decimal::ZERO) => "专款不足",
            _ => "核账通过",
        };
        let alarm = run.alarm.as_deref().map(|code| match code {
            "CancelOnly(StaleMarket)" => "等待新鲜盘口，暂缓新增",
            "feed_offline" => "行情断线",
            "missing_history" | "history_conflict_or_gap" => "历史行情缺失或冲突",
            "book_time" => "盘口时间异常",
            "clock_unavailable" => "交易所时钟不可用",
            "venue_unavailable" => "交易所暂不可用",
            "account_evidence_missing" => "账户核账证据不完整",
            "order_evidence_missing" => "订单归属或终态未核实，等待交易所确认",
            "absence_unconfirmed" => "未决订单查证不完整，保留占用",
            "expired_unobserved" => "过期请求未发现交易影响，等待重新核账",
            "placement_cooldown" => "连续提交未获确认，暂缓新增",
            "fill_conflict" => "成交记录冲突",
            "account_not_balanced" => "账户与账本未核平",
            "not_sent_signer_or_recheck" => "发送前检查未通过",
            "not_sent_signer_budget" => "签名前请求额度不足，未发送",
            "not_sent_signer" => "签名环节未通过，未发送",
            "not_sent_account_read" => "签名后未取得有效账户快照，未发送",
            "not_sent_account_check" => "签名后余额、费率或挂单检查未通过，未发送",
            "not_sent_final_check" => "发送前最终检查未通过，未发送",
            "not_sent_interrupted" => "准备期间状态变化，未发送",
            "transport_preflight_rejected" => "提交前本地检查未通过，未发送",
            "address_limit" => "账户请求额度不足",
            "read_only_Expired" | "read_only_expired" => "授权到期，仅查账",
            "read_only_Revoked" | "read_only_revoked" => "授权已撤销，仅查账",
            "outcome_unknown" => "订单结果未知",
            "unknown_order_exhausted" => "订单仍未确认，继续定期查证",
            "rejected_recheck_book" => "订单被拒，等待复核盘口",
            "rejected_review" => "挂单被拒，已暂停，请核查余额和报价规则",
            "revoked_check_resting_orders" => "授权已撤销，请核实遗留挂单",
            _ => "执行异常，请查看本机状态",
        });
        let decision = if ledger.halted() {
            "急跌禁买"
        } else if signal.side != 0 {
            "方向保护"
        } else if signal.dip_release && ledger.released() {
            "专款释放"
        } else if signal.rebuild {
            "收盘重建信号"
        } else {
            "保持网格"
        };
        let reason = format!(
            "{} · {decision} · 未决 {} · 待撤 {}",
            alarm.unwrap_or(status),
            pending,
            run.withdrawals.len()
        );
        let next = if intent == Intent::Paused {
            "已手动暂停，不新增挂单".into()
        } else if intent == Intent::Stopped {
            "已停止运行，请以交易所终态为准".into()
        } else if !run.withdrawals.is_empty() {
            "等待撤单确认，以交易所终态为准".into()
        } else if run.alarm.is_some() {
            "等待告警解除与账户核平".into()
        } else if ledger.halted() {
            "等待完整小时线、盘口恢复与核账通过".into()
        } else if signal.side != 0 {
            format!(
                "慢趋势平静后，连续 2 次收回 {:.3} 内恢复（已收回 {} 次）",
                signal.edge, signal.safe
            )
        } else {
            format!(
                "整点中心越过 {:.3} – {:.3} 或步距变动 ≥ {}% 触发调网",
                signal.center * (1. - signal.step),
                signal.center * (1. + signal.step),
                hype_grid::signal::STEP_RESET * 100.
            )
        };
        let mut summary = Summary::new(0, signal, ledger, reason);
        summary.status = Some(status.into());
        let network = match run.authority.binding().network() {
            Network::Mainnet => "主网",
            Network::Testnet => "测试网",
        };
        // Ledger keys are not chronological. Never emit the exchange IDs used for tie breaking.
        let mut fills = ledger
            .fills_from(i64::MIN)
            .rev()
            .filter(|f| f.time <= now)
            .take(SNAPSHOT_WINDOW)
            .map(view::fill)
            .collect::<Vec<_>>();
        fills.reverse();
        let frame = Frame {
            summary,
            signal: signal.clone(),
            bar: bar.clone(),
            status: status.into(),
            next,
            market: format!("{} · {network}", signal.market),
            funds: view::funds(ledger, signal.close, available),
            orders: view::orders(ledger, Some((0, &run.withdrawals))),
            fills,
            crash: run.circuit.active.map(view::crash_label),
            mode: "live".into(),
        };
        let health = json!({
            "observedAt": now, "lastSync": (run.last_sync > 0).then_some(run.last_sync),
            "verified": available.is_some(), "pending": pending, "withdrawals": run.withdrawals.len(),
            "intent": intent, "alarm": alarm, "window": SNAPSHOT_WINDOW
        });
        // Only observations and health change on most audits. Reuse one immutable
        // image directly, never a chain of deltas. Restart always starts a new anchor.
        let mut summary = frame.summary.clone();
        summary.seq = seq;
        summary.observed_at = Some(now);
        let image = Image { frame, candles };
        let mut hash = Sha256::new();
        serde_json::to_writer(&mut hash, &image)?;
        let digest: [u8; 32] = hash.finalize().into();
        let anchor = self
            .0
            .filter(|(prev, n)| *prev == digest && *n < seq)
            .map_or(seq, |(_, n)| n);
        status_row["archive"] = serde_json::to_value(Record {
            summary,
            health,
            anchor,
            image: (anchor == seq).then_some(image),
        })?;
        let bytes = serde_json::to_vec(&status_row)?;
        self.0 = Some((digest, anchor));
        Ok(bytes)
    }
}

type Api<T> = std::result::Result<T, StatusCode>;
const UNAVAILABLE: StatusCode = StatusCode::SERVICE_UNAVAILABLE;

impl Reader {
    fn new(latest: watch::Receiver<u64>, db: SnapshotReader) -> Self {
        Self {
            latest,
            db: Arc::new(std::sync::Mutex::new(ReaderState { db, snapshot: None })),
        }
    }

    async fn read<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut ReaderState, u64) -> Api<T> + Send + 'static,
    ) -> Api<T> {
        let end = *self.latest.borrow();
        let db = self.db.clone();
        tokio::task::spawn_blocking(move || {
            let mut db = db.lock().map_err(|_| UNAVAILABLE)?;
            f(&mut db, end)
        })
        .await
        .map_err(|_| UNAVAILABLE)?
    }
}

fn record(db: &SnapshotReader, seq: u64) -> Api<Option<Record>> {
    let bytes = db
        .snapshot(seq)
        .map_err(|_| UNAVAILABLE)?
        .ok_or(UNAVAILABLE)?;
    let row: Row = serde_json::from_slice(&bytes).map_err(|_| UNAVAILABLE)?;
    if row
        .archive
        .as_ref()
        .is_some_and(|r| r.summary.seq != seq || r.anchor == 0 || r.anchor > seq)
    {
        return Err(UNAVAILABLE);
    }
    Ok(row.archive)
}

fn summaries(db: &SnapshotReader, before: u64, n: usize) -> Api<Vec<Summary>> {
    #[derive(Deserialize)]
    struct Header {
        summary: Summary,
    }
    #[derive(Deserialize)]
    struct Index {
        archive: Option<Header>,
    }
    let mut items = Vec::new();
    for (seq, bytes) in db.history(before, n).map_err(|_| UNAVAILABLE)? {
        let row: Index = serde_json::from_slice(&bytes).map_err(|_| UNAVAILABLE)?;
        if let Some(r) = row.archive {
            if r.summary.seq != seq {
                return Err(UNAVAILABLE);
            }
            items.push(r.summary);
        }
    }
    Ok(items)
}

fn archived(db: &SnapshotReader, end: u64, point: Point) -> Api<Value> {
    if end == 0 {
        return Err(UNAVAILABLE);
    }
    let mut seq = point.seq.unwrap_or(end);
    if seq == 0 || seq >= i64::MAX as u64 {
        return Err(StatusCode::BAD_REQUEST);
    }
    if seq > end {
        return Err(StatusCode::NOT_FOUND);
    }
    if let Some(close) = point.close {
        // Multiple audits share one close. Only search at or before the selected record.
        let mut lo = 1;
        while lo < seq {
            let mid = lo + (seq - lo) / 2;
            if record(db, mid)?.is_none_or(|row| row.summary.time < close) {
                lo = mid + 1;
            } else {
                seq = mid;
            }
        }
    }
    let row = record(db, seq)?.ok_or(if point.seq.is_none() && point.close.is_none() {
        UNAVAILABLE
    } else {
        StatusCode::NOT_FOUND
    })?;
    if point.close.is_some_and(|close| close != row.summary.time) {
        return Err(StatusCode::NOT_FOUND);
    }
    let image = if row.anchor == seq {
        row.image
    } else {
        record(db, row.anchor)?.and_then(|a| a.image)
    };
    let Image { mut frame, candles } = image.ok_or(UNAVAILABLE)?;
    if frame.mode != "live" || frame.signal.close_ms != row.summary.time {
        return Err(UNAVAILABLE);
    }
    frame.summary = row.summary;
    for (i, order) in frame.orders.iter_mut().enumerate() {
        order["id"] = json!(format!("#{seq}-{}", i + 1));
    }
    let timeline = summaries(db, seq + 1, SNAPSHOT_WINDOW)?;
    let mut data = frame.as_snapshot(candles, &frame.fills, timeline);
    data["monitor"] = row.health;
    Ok(data)
}

// Keep the encoded latest projection until either a new commit is announced or
// SQLite observes an external commit. Historical reads always verify their rows.
async fn snapshot_response(State(rx): State<Reader>, Query(point): Query<Point>) -> Api<Response> {
    let current = point.seq.is_none() && point.close.is_none();
    let bytes = rx
        .read(move |db, end| {
            let version = if current {
                db.db.data_version().map_err(|_| UNAVAILABLE)?
            } else {
                0
            };
            if current {
                if let Some(value) = db.snapshot.as_ref()
                    && value.seq == end
                    && value.version == version
                {
                    return Ok(value.bytes.clone());
                }
                // Discard before rebuilding so failures cannot resurrect a stale value.
                db.snapshot = None;
            }
            let data = archived(&db.db, end, point)?;
            let bytes = Bytes::from(serde_json::to_vec(&data).map_err(|_| UNAVAILABLE)?);
            if current {
                // Tag with the version observed BEFORE the read. A concurrent commit
                // therefore invalidates this result on the next request as well.
                db.snapshot = Some(CachedSnapshot {
                    seq: end,
                    version,
                    bytes: bytes.clone(),
                });
            }
            Ok(bytes)
        })
        .await?;
    Ok(([(header::CONTENT_TYPE, "application/json")], bytes).into_response())
}

async fn history(State(rx): State<Reader>, Query(page): Query<Page>) -> Api<Json<Vec<Summary>>> {
    let n = page.size()?;
    rx.read(move |db, end| summaries(&db.db, page.before.unwrap_or(u64::MAX).min(end + 1), n))
        .await
        .map(Json)
}

async fn events(State(rx): State<Reader>) -> Response {
    server::event_stream(WatchStream::new(rx.latest).filter(|seq| *seq != 0))
}

fn password_digest(password: &str) -> Result<[u8; 32]> {
    // Reuse the HTTP client's Basic encoder. Build only, never send a request.
    let request = reqwest::Client::builder()
        .no_proxy()
        .build()?
        .get("http://127.0.0.1/")
        .basic_auth("grid", Some(password))
        .build()?;
    Ok(Sha256::digest(request.headers()[header::AUTHORIZATION].as_bytes()).into())
}

pub async fn start(
    port: u16,
    path: &Path,
    scope: &str,
    silent: bool,
    hosted: bool,
    network: Network,
    coin: String,
) -> Result<Monitor> {
    if !silent
        && (!io::stdin().is_terminal()
            || !io::stderr().is_terminal()
            || !io::stdout().is_terminal())
    {
        return Err("--monitor requires an interactive terminal without redirection".into());
    }
    let root = path
        .parent()
        .ok_or("monitor database directory unavailable")?;
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
    let host = listener.local_addr()?.to_string();
    let (password, digest) = credentials(root)?;
    let discovery = DiscoveryFile::create(root, &host, &password)?;
    let (tx, latest) = watch::channel(0);
    let rx = Reader::new(latest, SnapshotReader::open(path, scope)?);
    let api = Router::new()
        .route("/v1/snapshot", get(snapshot_response))
        .route("/v1/history", get(history))
        .route("/v1/events", get(events))
        .with_state(rx)
        .merge(server::candle_routes(Some((network, coin)))?);
    let app = server::routes(api, host.clone(), Some(digest), hosted);
    let (stop, shutdown) = oneshot::channel();
    if !silent {
        writeln!(
            io::stderr().lock(),
            "只读监控 http://{host}/  用户 grid  密码文件 {}",
            password.0.display()
        )?;
    }
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown.await;
            })
            .await;
    });
    Ok(Monitor {
        tx,
        _stop: stop,
        _password: password,
        _discovery: discovery,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, handler::Handler, http::Request, middleware};
    use hype_grid::{
        WARMUP,
        authority::{Binding, Preview, Terms},
        ledger::{Due, Fill, Ledger, Limits, Purpose, Token},
        market::{QuoteBounds, Side, mainnet_fixture},
        simulation::{Assumption, Simulation, synthetic},
    };
    use rust_decimal::dec;

    async fn snapshot(state: State<Reader>, point: Query<Point>) -> Api<Json<Value>> {
        let response = snapshot_response(state, point).await?;
        let bytes = axum::body::to_bytes(response.into_body(), 1_000_000)
            .await
            .map_err(|_| UNAVAILABLE)?;
        serde_json::from_slice(&bytes)
            .map(Json)
            .map_err(|_| UNAVAILABLE)
    }

    /// Isolated, repeatable HTTP benchmark. No accounts or external requests.
    #[tokio::test]
    #[ignore]
    async fn network_snapshot_benchmark() {
        let root = scratch();
        let path = root.join("network.sqlite");
        let mut store = hype_grid::store::Store::open(&path, "network-perf").unwrap();
        let mut engine = Simulation::demo(Assumption::Normal);
        for i in 0..WARMUP {
            engine.advance(synthetic(i as u64)).unwrap();
        }
        let mut candles = Vec::new();
        for seq in 1..=200 {
            let i = WARMUP as u64 + seq - 1;
            let change = engine.advance(synthetic(i)).unwrap().unwrap();
            let mut frame = Frame::project(&engine, &change, seq, "fixture").unwrap();
            frame.mode = "live".into();
            candles.push(frame.bar.clone());
            if candles.len() > SNAPSHOT_WINDOW {
                candles.remove(0);
            }
            let record = Record {
                summary: frame.summary.clone(),
                health: json!({"observedAt": i}),
                anchor: seq,
                image: Some(Image {
                    frame,
                    candles: candles.clone(),
                }),
            };
            store
                .commit(
                    seq - 1,
                    i as i64,
                    "fixture",
                    b"offline-checkpoint",
                    &serde_json::to_vec(&json!({"archive": record})).unwrap(),
                )
                .unwrap();
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = listener.local_addr().unwrap().to_string();
        let (tx, latest) = watch::channel(200);
        let rx = Reader::new(latest, SnapshotReader::open(&path, "network-perf").unwrap());
        let api = Router::new()
            .route("/v1/snapshot", get(snapshot_response))
            .with_state(rx);
        let app = server::routes(api, host.clone(), None, false);
        let task = tokio::spawn(async move { axum::serve(listener, app).await });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        for (label, suffix) in [("latest", ""), ("historical", "?seq=200")] {
            let url = format!("http://{host}/v1/snapshot{suffix}");
            let mut samples = Vec::new();
            let mut bytes = 0;
            for i in 0..220 {
                let start = std::time::Instant::now();
                let response = client.get(&url).send().await.unwrap();
                assert_eq!(response.status(), StatusCode::OK);
                let body = response.bytes().await.unwrap();
                if i >= 20 {
                    samples.push(start.elapsed().as_secs_f64() * 1000.);
                    bytes = body.len();
                }
            }
            samples.sort_by(f64::total_cmp);
            println!(
                "NETWORK_HTTP path={label} repeat_seq=200 requests={} bytes={} median_ms={:.4} p95_ms={:.4}",
                samples.len(),
                bytes,
                samples[samples.len() / 2],
                samples[samples.len() * 95 / 100]
            );
        }
        drop(tx);
        task.abort();
        let _ = task.await;
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn latest_response_cache_observes_commits_and_external_corruption() {
        let root = scratch();
        let path = root.join("cache.sqlite");
        let mut store = hype_grid::store::Store::open(&path, "cache-test").unwrap();
        let mut engine = Simulation::demo(Assumption::Normal);
        for i in 0..WARMUP {
            engine.advance(synthetic(i as u64)).unwrap();
        }
        let (tx, latest) = watch::channel(0);
        let rx = Reader::new(latest, SnapshotReader::open(&path, "cache-test").unwrap());
        for seq in 1..=2 {
            let change = engine
                .advance(synthetic(WARMUP as u64 + seq - 1))
                .unwrap()
                .unwrap();
            let mut frame = Frame::project(&engine, &change, seq, "fixture").unwrap();
            frame.mode = "live".into();
            let record = Record {
                summary: frame.summary.clone(),
                health: json!({}),
                anchor: seq,
                image: Some(Image {
                    candles: vec![frame.bar.clone()],
                    frame,
                }),
            };
            store
                .commit(
                    seq - 1,
                    1,
                    "fixture",
                    b"offline-checkpoint",
                    &serde_json::to_vec(&json!({"archive": record})).unwrap(),
                )
                .unwrap();
            tx.send_replace(seq);
            for _ in 0..2 {
                let response = snapshot_response(
                    State(rx.clone()),
                    Query(Point {
                        seq: None,
                        close: None,
                    }),
                )
                .await
                .unwrap();
                assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
                let bytes = axum::body::to_bytes(response.into_body(), 1_000_000)
                    .await
                    .unwrap();
                let value: Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(value["seq"], seq);
            }
        }
        // A different connection changing an old row must invalidate the latest
        // cached response and fail integrity verification of its timeline.
        let external = rusqlite::Connection::open(&path).unwrap();
        external
            .execute("UPDATE snapshots SET snapshot=x'00' WHERE seq=1", [])
            .unwrap();
        assert_eq!(
            snapshot_response(
                State(rx.clone()),
                Query(Point {
                    seq: None,
                    close: None
                })
            )
            .await
            .unwrap_err(),
            UNAVAILABLE
        );
        assert!(rx.db.lock().unwrap().snapshot.is_none());
        drop(external);
        drop(rx);
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn auth_is_same_origin_and_mandatory() {
        let digest = password_digest("offline-test").unwrap();
        let guard = middleware::from_fn_with_state(
            ("127.0.0.1:1234".to_owned(), Some(digest)),
            server::local,
        );
        let handler = (|| async { StatusCode::OK }).layer(guard);
        let basic = "Basic Z3JpZDpvZmZsaW5lLXRlc3Q=";
        for (host, origin, credential, expected) in [
            (
                "127.0.0.1:1234",
                "http://127.0.0.1:1234",
                None,
                StatusCode::UNAUTHORIZED,
            ),
            (
                "127.0.0.1:1234",
                "http://127.0.0.1:1234",
                Some("Basic bad"),
                StatusCode::UNAUTHORIZED,
            ),
            (
                "127.0.0.1:1234",
                "http://127.0.0.1:9999",
                Some(basic),
                StatusCode::FORBIDDEN,
            ),
            (
                "example.invalid",
                "http://127.0.0.1:1234",
                Some(basic),
                StatusCode::FORBIDDEN,
            ),
            (
                "127.0.0.1:1234",
                "http://127.0.0.1:1234",
                Some(basic),
                StatusCode::OK,
            ),
        ] {
            let mut req = Request::builder()
                .header(header::HOST, host)
                .header(header::ORIGIN, origin);
            if let Some(value) = credential {
                req = req.header(header::AUTHORIZATION, value);
            }
            let response = handler
                .clone()
                .call(req.body(Body::empty()).unwrap(), ())
                .await;
            assert_eq!(response.status(), expected);
            if expected == StatusCode::UNAUTHORIZED {
                assert!(response.headers().contains_key(header::WWW_AUTHENTICATE));
            }
            if expected == StatusCode::OK {
                assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            }
        }
    }

    fn scratch() -> PathBuf {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("monitor-test-{}", random_hex().unwrap()));
        fs::create_dir(&path).unwrap();
        path
    }

    #[tokio::test]
    async fn silent_monitor_serves_authenticated_snapshots_and_cleans_up() {
        let root = scratch();
        let path = root.join("history.sqlite");
        let mut store = hype_grid::store::Store::open(&path, "test").unwrap();
        let mut engine = Simulation::demo(Assumption::Normal);
        for i in 0..WARMUP {
            engine.advance(synthetic(i as u64)).unwrap();
        }
        let change = engine.advance(synthetic(WARMUP as u64)).unwrap().unwrap();
        let mut frame = Frame::project(&engine, &change, 1, "fixture").unwrap();
        frame.mode = "live".into();
        let record = Record {
            summary: frame.summary.clone(),
            health: json!({"intent": "Running"}),
            anchor: 1,
            image: Some(Image {
                candles: vec![frame.bar.clone()],
                frame,
            }),
        };
        let bytes = serde_json::to_vec(&json!({"archive": record})).unwrap();
        store
            .commit(
                0,
                engine.model.signal().unwrap().close_ms,
                "fixture",
                b"checkpoint",
                &bytes,
            )
            .unwrap();
        let monitor = start(
            0,
            &path,
            "test",
            true,
            true,
            Network::Mainnet,
            "@107".into(),
        )
        .await
        .unwrap();
        monitor.committed(1);
        let discovery = root.join("monitor.json");
        let info: Value = serde_json::from_slice(&fs::read(&discovery).unwrap()).unwrap();
        let key = root.join(info["keyFile"].as_str().unwrap());
        assert!(
            key.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("monitor-")
        );
        assert_eq!(key.extension().unwrap(), "key");
        let password = fs::read_to_string(&key).unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let url = format!("http://{}/v1/snapshot", info["host"].as_str().unwrap());
        assert_eq!(
            client.get(&url).send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        let response = client
            .get(&url)
            .basic_auth("grid", Some(&password))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let snapshot: Value = response.json().await.unwrap();
        assert_eq!(snapshot["seq"], 1);
        assert_eq!(snapshot["mode"], "live");
        assert_eq!(monitor.host(), info["host"].as_str().unwrap());
        for page in ["/", "/embed", "/assets/app.js", "/assets/app.css"] {
            let url = format!("http://{}{page}", monitor.host());
            assert_eq!(
                client
                    .get(url)
                    .basic_auth("grid", Some(&password))
                    .send()
                    .await
                    .unwrap()
                    .status(),
                StatusCode::NOT_FOUND
            );
        }
        let candles = format!(
            "http://{}/v1/candles?interval=5m",
            info["host"].as_str().unwrap()
        );
        assert_eq!(
            client.get(&candles).send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            client
                .get(&candles)
                .basic_auth("grid", Some(&password))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            client
                .post(&url)
                .basic_auth("grid", Some(&password))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
        drop(monitor);
        assert!(!discovery.exists());
        assert!(!key.exists());
        drop(client);
        drop(store);
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while fs::remove_dir_all(&root).is_err() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn passwords_are_private_unique_and_removed_on_drop() {
        let root = scratch();
        let (one, digest) = credentials(&root).unwrap();
        let (two, other) = credentials(&root).unwrap();
        let text = fs::read_to_string(&one.0).unwrap();
        assert!(text.len() == 32 && text.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(digest == password_digest(&text).unwrap() && digest != other);
        assert!(!one.0.to_string_lossy().contains(&text));
        assert!(PasswordFile::create(one.0.clone(), "refuse-overwrite").is_err());
        assert!(fs::read_to_string(&one.0).unwrap() == text);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&one.0).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        drop(one);
        assert!(two.0.is_file());
        drop(two);
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn discovery_describes_monitor_and_is_removed_with_it() {
        let root = scratch();
        let password = PasswordFile::create(root.join("monitor-test.key"), "offline-test").unwrap();
        let before = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let discovery = DiscoveryFile::create(&root, "127.0.0.1:50178", &password).unwrap();
        let after = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let path = root.join("monitor.json");
        let value: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(value["mode"], "live");
        assert_eq!(value["pid"], std::process::id());
        assert_eq!(value["host"], "127.0.0.1:50178");
        assert_eq!(value["keyFile"], "monitor-test.key");
        let started = u128::from(value["startedAt"].as_u64().unwrap());
        assert!((before..=after).contains(&started));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let (tx, _) = watch::channel(0);
        let (stop, _) = oneshot::channel();
        let monitor = Monitor {
            tx,
            _stop: stop,
            _password: password,
            _discovery: discovery,
        };
        assert_eq!(fs::read_dir(&root).unwrap().count(), 2);
        drop(monitor);
        assert!(!path.exists());
        assert!(!root.join("monitor-test.key").exists());
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn discovery_preserves_replacements_and_cleans_failed_writes() {
        let root = scratch();
        let password = PasswordFile::create(root.join("test.key"), "offline-test").unwrap();
        let discovery = DiscoveryFile::create(&root, "127.0.0.1:1234", &password).unwrap();
        let path = root.join("monitor.json");
        fs::write(&path, b"unknown replacement").unwrap();
        drop(discovery);
        assert_eq!(fs::read(&path).unwrap(), b"unknown replacement");
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(DiscoveryFile::create(&root, "127.0.0.1:1234", &password).is_err());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 2);
        fs::remove_dir(&path).unwrap();
        drop(password);
        fs::remove_dir(root).unwrap();
    }

    #[tokio::test]
    async fn projection_keeps_closed_bars_separate_from_account_updates() {
        let root = scratch();
        let path = root.join("history.sqlite");
        let mut store = hype_grid::store::Store::open(&path, "test").unwrap();
        let (tx, latest) = watch::channel(0);
        let rx = Reader::new(latest, SnapshotReader::open(&path, "test").unwrap());
        let (stop, shutdown) = oneshot::channel();
        let password = PasswordFile::create(root.join("test.key"), "offline-test").unwrap();
        let discovery = DiscoveryFile::create(&root, "127.0.0.1:1234", &password).unwrap();
        let monitor = Monitor {
            tx,
            _stop: stop,
            _password: password,
            _discovery: discovery,
        };
        let m = mainnet_fixture();
        let bars: Vec<_> = (0..=WARMUP as u64).map(synthetic).collect();
        let t = bars.last().unwrap().close_ms();
        let binding = Binding::new(
            Network::Mainnet,
            "0x2222222222222222222222222222222222222222",
            "offline-test",
            b"offline-config",
            Terms {
                expires_ms: t + 600_000,
                cleanup_ms: 1000,
                allow_restart: false,
            },
        )
        .unwrap();
        let auth = Preview::new(binding.clone(), t)
            .unwrap()
            .approve(&binding, t + 1)
            .unwrap();
        let mut run = Session::new(
            auth,
            Ledger::new("private-scope".into(), Limits::simulation(), vec![]).unwrap(),
            t,
        );
        let mut model = Model::new(&m.coin);
        let read = |seq| snapshot(State(rx.clone()), Query(Point { seq, close: None }));
        let mut archive = Archive::default();
        let mut seq = 0;
        let mut publish = |run: &Session, model: &Model, account: Option<&Account>, now| {
            if model.signal().is_none() {
                return;
            }
            let bytes = archive
                .encode(json!({}), seq + 1, run, model, account, now)
                .unwrap();
            seq = store
                .commit(seq, now, "fixture", b"private-checkpoint", &bytes)
                .unwrap();
            monitor.committed(seq);
        };
        publish(&run, &model, None, t);
        assert_eq!(
            read(None).await.unwrap_err(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        run.sync(&mut model, &bars, t).unwrap();
        let account = Account {
            total_cash: dec!(900),
            total_hype: dec!(2),
            free_cash: dec!(300),
            free_hype: dec!(1),
            manual_buys: dec!(0),
            manual_sells: dec!(0),
            manual_cost: dec!(0),
            reported: vec![],
        };
        publish(&run, &model, Some(&account), t + 1);
        let id = run
            .ledger
            .prepare(
                &m,
                &account,
                QuoteBounds {
                    min_price: dec!(20),
                    max_price: dec!(180),
                    best_bid: dec!(80),
                    best_ask: dec!(81),
                },
                Due {
                    side: Side::Buy,
                    price: dec!(70),
                    qty: dec!(1),
                    time: t + 2,
                    purpose: Purpose::Grid,
                },
            )
            .unwrap();
        run.ledger.dispatch_checked(&id, &account).unwrap();
        run.ledger.ack(&id, 87654321).unwrap();
        let fill = Fill {
            oid: 87654321,
            tid: 12345678,
            time: t + 4,
            side: Side::Buy,
            price: dec!(70),
            qty: dec!(0.25),
            fee: dec!(0),
            token: Token::HYPE,
        };
        run.ledger.fill(&id, fill).unwrap();
        run.alarm = Some("private-unknown-alarm".into());
        run.withdrawals.push(id.clone());
        publish(&run, &model, None, t + 5);
        publish(&run, &model, None, t + 5);
        let Json(data) = read(None).await.unwrap();
        assert_eq!(data["mode"], "live");
        assert_eq!(data["monitor"]["withdrawals"], 1);
        assert_eq!(data["next"], "等待撤单确认，以交易所终态为准");
        assert_eq!(data["orders"][0]["status"], "待撤 · 未确认");
        assert_eq!(data["orders"][0]["onBook"], false);
        assert_eq!(data["fills"].as_array().unwrap().len(), 1);
        assert_eq!(data["fills"][0]["time"], t + 4);
        for key in ["freeCash", "freeHype", "reserved", "gap"] {
            assert!(data["funds"][key].is_null());
        }
        for private in [
            &id[..],
            "private-",
            "offline-config",
            "87654321",
            "12345678",
            "nonce",
            "account_sha256",
        ] {
            assert!(!data.to_string().contains(private));
        }
        let candles = data["candles"].as_array().unwrap();
        assert_eq!(data["monitor"]["window"], 160);
        assert_eq!(candles.len(), SNAPSHOT_WINDOW);
        assert!(
            candles
                .windows(2)
                .all(|w| w[0]["T"].as_i64() < w[1]["T"].as_i64())
        );
        let Json(old) = read(Some(1)).await.unwrap();
        assert_eq!(old["funds"]["cash"], "480");
        assert_eq!(old["funds"]["freeCash"], "180");
        assert_eq!(old["timeline"].as_array().unwrap().len(), 1);
        assert_eq!(old["fills"], json!([]));
        for _ in 0..SNAPSHOT_WINDOW {
            publish(&run, &model, None, t + 6);
        }
        assert_eq!(read(Some(1)).await.unwrap().0, old);
        assert_eq!(
            read(None).await.unwrap().0["timeline"]
                .as_array()
                .unwrap()
                .len(),
            SNAPSHOT_WINDOW
        );
        assert_eq!(read(Some(164)).await.unwrap_err(), StatusCode::NOT_FOUND);
        let current = read(None).await.unwrap().0;
        assert_eq!(current["orders"][0]["id"], "#163-1");
        assert_eq!(current["monitor"]["observedAt"], t + 6);
        assert_eq!(current["orders"][0]["key"], data["orders"][0]["key"]);
        let via_close = snapshot(
            State(rx.clone()),
            Query(Point {
                seq: Some(163),
                close: Some(t),
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(via_close, old);
        assert_eq!(
            snapshot(
                State(rx.clone()),
                Query(Point {
                    seq: Some(163),
                    close: Some(t - 1)
                })
            )
            .await
            .unwrap_err(),
            StatusCode::NOT_FOUND
        );
        assert!(
            store.snapshot(163).unwrap().unwrap().len()
                < store.snapshot(2).unwrap().unwrap().len() / 4
        );
        let page = serde_json::from_value(json!({"limit": 200})).unwrap();
        let Json(all) = history(State(rx.clone()), Query(page)).await.unwrap();
        assert_eq!(all.len(), 163);
        assert_eq!(all[0].seq, 1);
        let page = serde_json::from_value(json!({"before": 10,"limit": 2})).unwrap();
        let Json(items) = history(State(rx.clone()), Query(page)).await.unwrap();
        assert_eq!(items.iter().map(|i| i.seq).collect::<Vec<_>>(), [8, 9]);
        let stream = events(State(rx.clone())).await;
        drop(monitor);
        assert!(shutdown.await.is_err());
        let bytes = axum::body::to_bytes(stream.into_body(), 128).await.unwrap();
        assert!(
            std::str::from_utf8(&bytes)
                .unwrap()
                .contains("{\"seq\":163}")
        );
        drop(rx);
        drop(store);
        assert!(SnapshotReader::open(&path, "different").is_err());
        let mut store = hype_grid::store::Store::open(&path, "test").unwrap();
        let head = store.latest().unwrap().unwrap();
        assert_eq!(head.seq, 163);
        let mut fresh = Archive::default();
        let bytes = fresh
            .encode(json!({}), 164, &run, &model, None, t + 7)
            .unwrap();
        let end = store
            .commit(head.seq, t + 7, "restart", b"private-checkpoint", &bytes)
            .unwrap();
        let db = SnapshotReader::open(&path, "test").unwrap();
        assert_eq!(
            archived(
                &db,
                end,
                Point {
                    seq: Some(1),
                    close: None
                }
            )
            .unwrap(),
            old
        );
        assert_eq!(
            archived(
                &db,
                end,
                Point {
                    seq: Some(163),
                    close: None
                }
            )
            .unwrap(),
            current
        );
        assert_eq!(
            archived(
                &db,
                end,
                Point {
                    seq: None,
                    close: None
                }
            )
            .unwrap()["seq"],
            164
        );
        drop(db);
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn paper_and_simulation_share_snapshot_semantics() {
        let mut engine = Simulation::demo(Assumption::Normal);
        for i in 0..WARMUP {
            engine.advance(synthetic(i as u64)).unwrap();
        }
        let change = engine.advance(synthetic(WARMUP as u64)).unwrap().unwrap();
        let mut frame = Frame::project(&engine, &change, 1, "fixture").unwrap();
        let mut expected = view::snapshot(std::slice::from_ref(&frame), &[]).unwrap();
        assert_eq!(expected["mode"], "simulation");
        expected["mode"] = json!("paper");
        frame.mode = "paper".into();
        assert_eq!(view::snapshot(&[frame], &[]).unwrap(), expected);
    }
}
