//! Hyperliquid REST. This module never signs, logs payloads or retries a write.
use grid_engine::{
    BAR_INTERVAL, BAR_MS,
    candle::Candle,
    market::{MAX_BATCH_ORDERS, Market, Network, Side},
};
use reqwest::{Client, StatusCode};
use rust_decimal::{Decimal as D, dec};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};

mod account;
mod exchange;
mod fills;
mod recovery;
pub use account::AccountClient;
pub use fills::parse_fill;
pub use grid_engine::evidence::{
    Fees, OpenOrder, OrderId, OrderState, OrderStatus, Outcome, Snapshot, VenueError,
};

type Result<T> = std::result::Result<T, VenueError>;
use VenueError::{Data, Gap};

fn decimal(value: &Value) -> Result<D> {
    let s = value.as_str().ok_or(Data)?;
    let unsigned = s.strip_prefix('-').unwrap_or(s);
    let (whole, part) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    if whole.is_empty()
        || unsigned.ends_with('.')
        || !whole
            .bytes()
            .chain(part.bytes())
            .all(|c| c.is_ascii_digit())
    {
        return Err(Data);
    }
    let n = D::from_str_exact(s).map_err(|_| Data)?;
    if n.abs() > dec!(1000000000000) || n.normalize().scale() > 12 {
        return Err(Data);
    }
    Ok(n)
}
pub(crate) fn positive(v: &Value) -> Result<D> {
    let n = decimal(v)?;
    (n > D::ZERO).then_some(n).ok_or(Data)
}
fn id(v: &Value) -> Result<u64> {
    v.as_u64().filter(|n| *n != 0).ok_or(Data)
}
fn time(v: &Value) -> Result<i64> {
    v.as_i64().filter(|n| *n > 0).ok_or(Data)
}
fn side(v: &Value) -> Result<Side> {
    match v.as_str() {
        Some("B") => Ok(Side::Buy),
        Some("A") => Ok(Side::Sell),
        _ => Err(Data),
    }
}

fn wall_ms() -> Result<i64> {
    grid_engine::unix_ms().ok_or(VenueError::Clock)
}

/// Short-lived exchange time bounds, advanced by the monotonic clock.
#[derive(Debug)]
pub struct Clock {
    network: Network,
    sampled: Instant,
    wall: i64,
    low: i64,
    high: i64,
}
impl Clock {
    fn interval(&self, wall: i64, elapsed: Duration) -> Result<(i64, i64)> {
        if elapsed > Duration::from_secs(60) || wall < self.wall {
            return Err(VenueError::Clock);
        }
        let ms = elapsed.as_millis() as i64;
        if (wall - self.wall).abs_diff(ms) > 100 {
            return Err(VenueError::Clock);
        }
        Ok((self.low + ms, self.high + ms))
    }
    /// Use the lower bound for closed bars and the upper bound for grant deadlines.
    pub fn bounds_ms(&self) -> Result<(i64, i64)> {
        self.interval(wall_ms()?, self.sampled.elapsed())
    }
    pub fn now_ms(&self) -> Result<i64> {
        let (low, high) = self.bounds_ms()?;
        if low / BAR_MS != high / BAR_MS {
            return Err(VenueError::Clock);
        }
        Ok(low)
    }
}

/// Public candleSnapshot retention includes the currently forming candle.
pub const CANDLE_SNAPSHOT_LIMIT: usize = 5_000;
pub(crate) const BOOK_TTL: Duration = Duration::from_secs(5);

pub fn book_time_valid(time: i64, high: i64) -> bool {
    time > 0 && time <= high && Duration::from_millis(high.abs_diff(time)) <= BOOK_TTL
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Book {
    pub bid: D,
    pub ask: D,
    pub time: i64,
}

fn parse_book(v: &Value, market: &Market, (low, high): (i64, i64)) -> Result<Book> {
    let at = time(&v["time"])?;
    if !book_time_valid(at, high) || at > low + 2_000 {
        return Err(VenueError::Clock);
    }
    let levels = v["levels"].as_array().ok_or(Data)?;
    if v["coin"] != market.coin || levels.len() != 2 {
        return Err(Data);
    }
    let best = |i: usize| {
        let rows = levels[i]
            .as_array()
            .filter(|a| !a.is_empty() && a.len() <= 20)
            .ok_or(Data)?;
        let mut last = None;
        for row in rows {
            let px = positive(&row["px"])?;
            positive(&row["sz"])?;
            id(&row["n"])?;
            if last.is_some_and(|p| if i == 0 { px >= p } else { px <= p }) {
                return Err(Data);
            }
            last = Some(px);
        }
        positive(&rows[0]["px"])
    };
    let (bid, ask) = (best(0)?, best(1)?);
    if bid >= ask {
        return Err(Data);
    }
    Ok(Book { bid, ask, time: at })
}

fn closed_page(v: &Value, market: &Market, start: i64, until: i64) -> Result<Vec<Candle>> {
    let rows = v.as_array().ok_or(Data)?;
    let mut next = start;
    let mut bars: Vec<Candle> = Vec::new();
    for row in rows {
        for key in ["o", "h", "l", "c", "v"] {
            positive(&row[key])?;
        }
        let bar = Candle::deserialize(row).map_err(|_| Data)?;
        bar.validate(&market.coin, until).map_err(|_| Data)?;
        if bars.last() == Some(&bar) {
            continue;
        }
        if bar.start != next {
            return Err(Gap);
        }
        next = bar.close_ms();
        bars.push(bar);
    }
    if next != until {
        return Err(Gap);
    }
    Ok(bars)
}

const SIGNER_WEIGHT: u32 = 60 + 60 + 20;
const ACCOUNT_WEIGHT: u32 = 20 + 20 + 20 + 2 + 2;
const CANDLE_WEIGHT: u32 = 29;
// Three clock samples, one candle request and a fallback book read.
const FEED_MARGIN: u32 = 3 * 2 + CANDLE_WEIGHT + 2;
const PLACEMENT_WEIGHT: u32 = SIGNER_WEIGHT + ACCOUNT_WEIGHT + 1 + FEED_MARGIN;

/// Read-only scheduling estimates. Actual requests still reserve their own weight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestWork {
    Audit,
    /// A normal audit followed by one signed placement.
    Place,
    /// Placement after the account has already been audited.
    Submit,
    /// A fresh audit already supplies identities. Cleanup can need separate lookups.
    Cancel {
        status_reads: usize,
    },
}

impl RequestWork {
    fn requirements(self, active_orders: usize, needs_history: bool) -> [(u64, u64); 2] {
        let status = (active_orders as u64).saturating_mul(2);
        let audit = status
            .saturating_add(if needs_history { 120 } else { 0 })
            .saturating_add(u64::from(ACCOUNT_WEIGHT + 20 + FEED_MARGIN));
        let regular = match self {
            Self::Audit => audit,
            Self::Place => audit.saturating_add(u64::from(PLACEMENT_WEIGHT - FEED_MARGIN)),
            Self::Submit => u64::from(PLACEMENT_WEIGHT),
            Self::Cancel { status_reads } => {
                let checks = (status_reads.min(MAX_BATCH_ORDERS) as u64) * 2;
                return [
                    (checks + u64::from(SIGNER_WEIGHT), 1060),
                    (checks + u64::from(SIGNER_WEIGHT + 1 + FEED_MARGIN), 1200),
                ];
            }
        };
        [(regular, 1000), (0, 1200)]
    }
}

// Snapshot weights once. Failed requests retain their ticket until expiry;
// only a validated response can reduce a ticket through its existing AtomicU32.
fn request_wait_at(
    requests: &VecDeque<(Instant, Arc<AtomicU32>)>,
    now: Instant,
    requirements: [(u64, u64); 2],
) -> Duration {
    let mut room = u64::MAX;
    for (weight, ceiling) in requirements {
        let Some(available) = ceiling.checked_sub(weight) else {
            return Duration::from_secs(60);
        };
        room = room.min(available);
    }
    let pending: Vec<_> = requests
        .iter()
        .map(|(at, weight)| (*at + Duration::from_secs(60), weight))
        .filter(|(expires, _)| *expires > now)
        .map(|(expires, weight)| (expires, u64::from(weight.load(Ordering::Relaxed))))
        .collect();
    let mut used: u64 = pending.iter().map(|(_, weight)| weight).sum();
    if used <= room {
        return Duration::ZERO;
    }
    for (expires, weight) in pending {
        used -= weight;
        if used <= room {
            return expires.saturating_duration_since(now);
        }
    }
    Duration::from_secs(60)
}

static REQUESTS: Mutex<VecDeque<(Instant, Arc<AtomicU32>)>> = Mutex::new(VecDeque::new());

/// Reserve headroom for order checks and cancellations across all clients in the process.
fn reserve(weight: u32, ceiling: u32) -> Result<Arc<AtomicU32>> {
    let mut q = REQUESTS.lock().map_err(|_| VenueError::RateLimit)?;
    while q
        .front()
        .is_some_and(|(at, _)| at.elapsed() >= Duration::from_secs(60))
    {
        q.pop_front();
    }
    if q.iter()
        .map(|(_, w)| w.load(Ordering::Relaxed))
        .sum::<u32>()
        + weight
        > ceiling
    {
        drop(q);
        eprintln!(
            "grid_perf at={} event=local_limit weight={weight} ceiling={ceiling}",
            wall_ms().unwrap_or_default()
        );
        return Err(VenueError::RateLimit);
    }
    let ticket = Arc::new(AtomicU32::new(weight));
    q.push_back((Instant::now(), ticket.clone()));
    Ok(ticket)
}

pub struct Venue {
    network: Network,
    http: Client,
}
impl Venue {
    pub fn new(network: Network) -> Result<Self> {
        let http = Client::builder()
            .https_only(true)
            .http1_only()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(4))
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| VenueError::Transport)?;
        Ok(Self { network, http })
    }
    /// Earliest local rolling-window headroom without reserving or releasing funds.
    /// `needs_history` includes a prior fill anchor or known cumulative executions.
    /// A later read can discover more work; every actual request still checks budget.
    pub fn request_wait(active_orders: usize, needs_history: bool, work: RequestWork) -> Duration {
        let now = Instant::now();
        REQUESTS.lock().map_or(Duration::from_secs(60), |requests| {
            request_wait_at(
                &requests,
                now,
                work.requirements(active_orders, needs_history),
            )
        })
    }

    pub fn read_headroom() -> bool {
        Self::request_wait(MAX_BATCH_ORDERS, true, RequestWork::Audit).is_zero()
    }
    pub fn audit_headroom() -> bool {
        Self::request_wait(MAX_BATCH_ORDERS, true, RequestWork::Place).is_zero()
    }
    /// Budget a full placement before allocating a client ID or a nonce.
    pub fn placement_headroom() -> bool {
        Self::request_wait(0, false, RequestWork::Submit).is_zero()
    }
    /// The isolated signer queries userRole twice (60 each) and extraAgents once (20).
    pub fn reserve_signer(&self) -> Result<()> {
        reserve(SIGNER_WEIGHT, 1060).map(|_| ())
    }
    fn host(&self) -> &'static str {
        self.network.api_origin()
    }
    async fn post(&self, path: &str, body: Vec<u8>) -> Result<Vec<u8>> {
        let mut resp = self
            .http
            .post(format!("{}{path}", self.host()))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body)
            .send()
            .await
            .map_err(|_| VenueError::Transport)?;
        match resp.status() {
            StatusCode::OK => (),
            StatusCode::TOO_MANY_REQUESTS => {
                eprintln!(
                    "grid_perf at={} event=http_429 path={path}",
                    wall_ms().unwrap_or_default()
                );
                return Err(VenueError::RateLimit);
            }
            _ => return Err(VenueError::Transport),
        }
        let max = if path == "/exchange" {
            16_384
        } else {
            8 * 1024 * 1024
        };
        let mut bytes = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|_| VenueError::Transport)? {
            if bytes.len() + chunk.len() > max {
                return Err(Data);
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }
    async fn info(&self, req: Value) -> Result<Value> {
        let (weight, ceiling) = match req["type"].as_str() {
            Some("orderStatus" | "spotClearinghouseState" | "clearinghouseState") => (2, 1180),
            Some("exchangeStatus" | "l2Book") => (2, 1000),
            Some("userFillsByTime" | "userFills" | "historicalOrders") => (120, 1150),
            Some("candleSnapshot") => (CANDLE_WEIGHT, 1000),
            _ => (20, 1000),
        };
        let ticket = reserve(weight, ceiling)?;
        let bytes = self
            .post("/info", serde_json::to_vec(&req).map_err(|_| Data)?)
            .await?;
        let reply: Value = serde_json::from_slice(&bytes).map_err(|_| Data)?;
        // Failed/cancelled requests retain the worst-case reservation.
        if matches!(
            req["type"].as_str(),
            Some("userFillsByTime" | "userFills" | "historicalOrders")
        ) {
            let n = reply
                .as_array()
                .filter(|rows| rows.len() <= 2000)
                .ok_or(Data)?
                .len();
            ticket.store(20 + (n as u32).div_ceil(20), Ordering::Relaxed);
        }
        Ok(reply)
    }
    fn check(&self, market: &Market) -> Result<()> {
        if market.network != self.network
            || market.sz_decimals != 2
            || market.quantity(D::ONE).is_err()
        {
            return Err(VenueError::Market);
        }
        Ok(())
    }
    pub async fn market(&self) -> Result<Market> {
        let meta = self.info(json!({"type":"spotMeta"})).await?;
        let market = Market::resolve(self.network, &meta).map_err(|_| VenueError::Market)?;
        self.check(&market)?;
        Ok(market)
    }
    pub async fn clock(&self) -> Result<Clock> {
        let wall = wall_ms()?;
        let sampled = Instant::now();
        let mut low = wall - 2_000;
        let mut high = wall + 2_000;
        for _ in 0..3 {
            let before = sampled.elapsed().as_millis() as i64;
            let status = self.info(json!({"type":"exchangeStatus"})).await?;
            let after = sampled.elapsed().as_millis() as i64;
            let server = time(&status["time"])?;
            if status.get("specialStatuses") != Some(&Value::Null) || server.abs_diff(wall) > 35_000
            {
                return Err(VenueError::Clock);
            }
            low = low.max(server - after - 2);
            high = high.min(server - before + 2);
        }
        if low > high || high - low > 2_000 {
            return Err(VenueError::Clock);
        }
        let clock = Clock {
            network: self.network,
            sampled,
            wall,
            low,
            high,
        };
        clock.bounds_ms()?;
        Ok(clock)
    }
    pub async fn candles(
        &self,
        market: &Market,
        count: usize,
        clock: &Clock,
    ) -> Result<Vec<Candle>> {
        self.check(market)?;
        if clock.network != self.network || !(1..CANDLE_SNAPSHOT_LIMIT).contains(&count) {
            return Err(Data);
        }
        let until = clock.now_ms()? / BAR_MS * BAR_MS;
        let mut start = until - count as i64 * BAR_MS;
        let mut bars = Vec::with_capacity(count);
        while start < until {
            let end = until.min(start + 480 * BAR_MS);
            let v = self
                .info(json!({"type":"candleSnapshot","req":{
                    "coin":market.coin,"interval":BAR_INTERVAL,"startTime":start,"endTime":end-1
                }}))
                .await?;
            bars.extend(closed_page(&v, market, start, end)?);
            start = end;
        }
        if clock.now_ms()? / BAR_MS * BAR_MS != until {
            return Err(VenueError::Clock);
        }
        Ok(bars)
    }
    pub async fn book(&self, market: &Market, clock: &Clock) -> Result<Book> {
        self.check(market)?;
        if clock.network != self.network {
            return Err(VenueError::Clock);
        }
        let v = self
            .info(json!({"type":"l2Book","coin":market.coin}))
            .await?;
        parse_book(&v, market, clock.bounds_ms()?)
    }
}

#[cfg(test)]
mod tests;
