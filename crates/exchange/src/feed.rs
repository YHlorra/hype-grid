//! Public HYPE/USDC only. A new connection always starts with a full REST replay.
use crate::venue::{BOOK_TTL, Book, Venue, VenueError, book_time_valid, positive};
use VenueError::{Clock, Data, Gap, Transport};
use futures_util::{SinkExt, StreamExt};
use grid_engine::{
    BAR_INTERVAL, BAR_MS, CHECKPOINT_BARS, MAX_CHECKPOINT_AGE_MS,
    candle::Candle,
    market::{Market, Network},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{
    sync::mpsc::Sender,
    time::{Instant, sleep, sleep_until, timeout, timeout_at},
};
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};

type Result<T> = std::result::Result<T, VenueError>;
pub const INITIAL_BARS: usize = CHECKPOINT_BARS + (MAX_CHECKPOINT_AGE_MS / BAR_MS) as usize;
const OVERLAP_BARS: usize = 2;
const HEARTBEAT: Duration = Duration::from_secs(20);
const PING: &str = r#"{"method":"ping"}"#;

#[derive(Debug)]
pub enum Tick {
    /// Invalidate the previous book and require reconciliation before resuming.
    Offline,
    /// Closed bars and the exchange time upper bound sampled just before publication.
    Sync(Vec<Candle>, i64),
    Book(Book),
}

/// Drop the receiver to stop. Only the offline barrier may wait for queue space.
pub async fn stream(network: Network, tx: Sender<Tick>) {
    let mut backoff = 3;
    let mut wait = 0;
    if !offline(&tx).await {
        return;
    }
    loop {
        let started = Instant::now() + Duration::from_secs(wait);
        let mut stage = "spotMeta/exchangeStatus";
        let result = tokio::select! {
            _ = tx.closed() => return,
            r = async { sleep_until(started).await; session(network, &tx, &mut stage).await } => r,
        };
        if !offline(&tx).await {
            return;
        }
        if let Err(error) = result {
            eprintln!("public feed offline ({network:?}, {stage}): {error}");
        }
        if started.elapsed() >= Duration::from_secs(60) {
            backoff = 3;
        }
        wait = if result == Err(VenueError::RateLimit) {
            60
        } else {
            backoff
        };
        backoff = (wait * 2).min(60);
    }
}

async fn offline(tx: &Sender<Tick>) -> bool {
    tx.send(Tick::Offline).await.is_ok()
}

fn publish(tx: &Sender<Tick>, tick: Tick) -> Result<()> {
    tx.try_send(tick).map_err(|_| Gap)
}

fn book(data: &Value, coin: &str, high: i64) -> Result<Book> {
    let time = data["time"].as_i64().ok_or(Data)?;
    if !book_time_valid(time, high) {
        return Err(Clock);
    }
    let levels = data["bbo"].as_array().ok_or(Data)?;
    if data["coin"] != coin || levels.len() != 2 {
        return Err(Data);
    }
    let best = |row: &Value| {
        if row["n"].as_u64().unwrap_or_default() == 0 {
            return Err(Data);
        }
        positive(&row["sz"])?;
        positive(&row["px"])
    };
    let (bid, ask) = (best(&levels[0])?, best(&levels[1])?);
    if bid >= ask {
        return Err(Data);
    }
    Ok(Book { bid, ask, time })
}

// WS candles may still change. Validate their identity and shape, never commit their prices.
fn candle_update(data: &Value, coin: &str, high: i64) -> Result<()> {
    let rows = match data {
        Value::Array(rows) if !rows.is_empty() => rows.as_slice(),
        Value::Object(_) => std::slice::from_ref(data),
        _ => return Err(Data),
    };
    for row in rows {
        let bar = Candle::deserialize(row).map_err(|_| Data)?;
        bar.validate(coin, bar.close_ms()).map_err(|_| Data)?;
        if bar.start > high || high - bar.start >= 2 * BAR_MS {
            return Err(Clock);
        }
    }
    Ok(())
}

#[derive(Default)]
struct Subscriptions {
    book: bool,
    candle: bool,
    pending: Option<Book>,
}

impl Subscriptions {
    // The initial snapshot can precede the pong. Recheck its age after the handshake.
    fn ready(&mut self, incoming: Option<Book>, waiting: bool) -> Option<Book> {
        if incoming.is_some() {
            self.pending = incoming;
        }
        if !self.book || !self.candle || waiting {
            return None;
        }
        self.pending.take()
    }

    fn confirm(&mut self, data: &Value, coin: &str) -> Result<()> {
        let sub = &data["subscription"];
        if data["method"] != "subscribe" || sub["coin"] != coin {
            return Err(Data);
        }
        match sub["type"].as_str() {
            Some("bbo") if !self.book => self.book = true,
            Some("candle") if !self.candle && sub["interval"] == BAR_INTERVAL => self.candle = true,
            _ => return Err(Data),
        }
        Ok(())
    }
}

fn check_history(bars: &[Candle], prev: Option<&Candle>, until: i64) -> Result<Candle> {
    let count = if prev.is_some() {
        OVERLAP_BARS
    } else {
        INITIAL_BARS
    };
    if bars.len() != count || prev.is_some_and(|bar| bars.first() != Some(bar)) {
        return Err(Gap);
    }
    bars.last()
        .filter(|b| b.close_ms() == until)
        .cloned()
        .ok_or(Gap)
}

fn closed_until(time: i64, (low, high): (i64, i64)) -> Result<Option<i64>> {
    if time > low || !book_time_valid(time, high) {
        return Err(Clock);
    }
    // No book is actionable while the exchange time bounds straddle a close.
    let until = low / BAR_MS * BAR_MS;
    Ok((time >= until && low / BAR_MS == high / BAR_MS).then_some(until))
}

fn sync_tick(bars: Vec<Candle>, book_time: i64, bounds: (i64, i64)) -> Result<Tick> {
    let close = bars.last().ok_or(Gap)?.close_ms();
    if closed_until(book_time, bounds)? != Some(close) {
        return Err(Clock);
    }
    Ok(Tick::Sync(bars, bounds.1))
}

// REST and WS can arrive in either order. Only newer timestamps reset the deadline.
fn advances(previous: Option<Book>, next: Book) -> Result<bool> {
    let Some(prev) = previous else {
        return Ok(true);
    };
    if next.time == prev.time && next != prev {
        return Err(Data);
    }
    Ok(next.time > prev.time)
}

async fn rest_book(venue: &Venue, market: &Market, clock: &crate::venue::Clock) -> Result<Book> {
    let snapshot = venue.book(market, clock).await?;
    let (low, _) = clock.bounds_ms()?;
    if snapshot.time > low {
        sleep(Duration::from_millis((snapshot.time - low) as u64)).await;
    }
    Ok(snapshot)
}

enum Input {
    Ws(Message),
    Rest(Result<Book>),
}

// Keep the in-flight HTTP future across control frames and timer wakeups.
async fn next_input(
    ws: impl Future<Output = Option<tokio_tungstenite::tungstenite::Result<Message>>>,
    rest: &mut Option<std::pin::Pin<Box<impl Future<Output = Result<Book>>>>>,
) -> Result<Input> {
    let msg = if let Some(request) = rest.as_mut() {
        tokio::select! {
            biased;
            reply = request => {
                *rest = None;
                return Ok(Input::Rest(reply));
            }
            msg = ws => msg,
        }
    } else {
        ws.await
    };
    Ok(Input::Ws(msg.ok_or(Transport)?.map_err(|_| Transport)?))
}

fn expires_at(now: Instant, deadline: Instant, snapshot: Book, high: i64) -> Result<Instant> {
    let age = Duration::from_millis(high.abs_diff(snapshot.time));
    if now >= deadline || snapshot.time > high || age >= BOOK_TTL {
        return Err(Clock);
    }
    Ok(now + (BOOK_TTL - age))
}

// The previous clock remains authoritative during a transport-only retry.
// Never change its sampled instant or any book/candle deadline here.
fn clock_refresh_retry(error: VenueError, bounds: Result<(i64, i64)>) -> Result<Duration> {
    if matches!(error, VenueError::Transport | VenueError::RateLimit) {
        bounds?;
        Ok(Duration::from_secs(5))
    } else {
        Err(error)
    }
}

async fn session(network: Network, tx: &Sender<Tick>, stage: &mut &'static str) -> Result<()> {
    let venue = Venue::new(network)?;
    let (market, mut clock) = tokio::try_join!(venue.market(), venue.clock())?;
    let coin = &market.coin;
    let url = network.ws_url();
    let config = WebSocketConfig::default()
        .max_frame_size(Some(65536))
        .max_message_size(Some(65536));
    let connect = async {
        let (mut ws, _) = connect_async_with_config(url, Some(config), true)
            .await
            .map_err(|err| match err {
                tokio_tungstenite::tungstenite::Error::Http(resp) if resp.status() == 429 => {
                    VenueError::RateLimit
                }
                _ => Transport,
            })?;
        for sub in [
            json!({"type":"candle", "coin":coin, "interval":BAR_INTERVAL}),
            json!({"type":"bbo", "coin":coin}),
        ] {
            ws.send(Message::text(
                json!({"method":"subscribe", "subscription":sub}).to_string(),
            ))
            .await
            .map_err(|_| Transport)?;
        }
        ws.send(Message::text(PING)).await.map_err(|_| Transport)?;
        Ok(ws)
    };
    *stage = "initial candleSnapshot";
    let mut initial = Some(venue.candles(&market, INITIAL_BARS, &clock).await?);
    *stage = "WS handshake";
    let mut ws = timeout(Duration::from_secs(10), connect)
        .await
        .map_err(|_| Transport)??;
    let mut ack = Subscriptions::default();
    let mut last = None::<Candle>;
    let mut last_ws = None::<Book>;
    let mut last_book = None::<Book>;
    let mut rest_after = Instant::now();
    let mut attempted = false;
    *stage = "WS subscriptions/pong/first book";
    let mut deadline = Instant::now() + BOOK_TTL;
    let mut ping = Instant::now() + HEARTBEAT;
    let mut awaiting_pong = true;
    // Candles are trade-driven. Allow a whole interval without a trade.
    let candle_limit = Duration::from_millis(BAR_MS as u64) + BOOK_TTL;
    let mut candle_deadline = Instant::now() + candle_limit;
    loop {
        // Clock sampling must not pause the order book. Venue clocks expire after 60 s.
        let mut refresh = Box::pin(async {
            sleep(Duration::from_secs(30)).await;
            loop {
                clock.bounds_ms()?;
                match venue.clock().await {
                    Ok(next) => break Ok(next),
                    Err(error) => {
                        let pause = clock_refresh_retry(error, clock.bounds_ms())?;
                        sleep(pause).await;
                    }
                }
            }
        });
        let mut rest = None;
        let updated = loop {
            let request_at = (deadline - Duration::from_secs(2)).max(rest_after);
            let event = tokio::select! {
                biased;
                _ = sleep_until(deadline.min(candle_deadline)) => {
                    *stage = if candle_deadline <= deadline { "candle timeout" }
                        else if initial.is_some() { "WS subscriptions/pong/first book timeout" }
                        else { "book timeout" };
                    return Err(Clock);
                }
                _ = sleep_until(ping) => {
                    if awaiting_pong { return Err(Transport); }
                    let send = ws.send(Message::text(PING));
                    timeout_at(deadline, send).await.map_err(|_| Transport)?.map_err(|_| Transport)?;
                    awaiting_pong = true;
                    ping = Instant::now() + HEARTBEAT;
                    continue;
                }
                next = &mut refresh => {
                    *stage = "exchangeStatus refresh";
                    break next?;
                }
                _ = sleep_until(request_at), if last_book.is_some() && !attempted => {
                    attempted = true;
                    rest_after = Instant::now() + Duration::from_secs(1);
                    rest = Some(Box::pin(rest_book(&venue, &market, &clock)));
                    continue;
                }
                input = next_input(ws.next(), &mut rest) => input?,
            };
            let incoming = match event {
                Input::Rest(Err(Transport)) => continue,
                Input::Rest(reply) => {
                    *stage = "REST l2Book";
                    Some(reply?)
                }
                Input::Ws(Message::Ping(_) | Message::Pong(_)) => continue,
                Input::Ws(Message::Text(text)) => {
                    let frame: Value = serde_json::from_str(&text).map_err(|_| Data)?;
                    let data = &frame["data"];
                    *stage = "exchange time bounds";
                    let (_, high) = clock.bounds_ms()?;
                    match frame["channel"].as_str() {
                        Some("subscriptionResponse") => {
                            ack.confirm(data, coin)?;
                            None
                        }
                        Some("pong") if awaiting_pong => {
                            awaiting_pong = false;
                            None
                        }
                        Some("candle") if ack.candle => {
                            *stage = "candle data";
                            candle_update(data, coin, high)?;
                            candle_deadline = Instant::now() + candle_limit;
                            None
                        }
                        Some("bbo") if ack.book => {
                            *stage = "bbo data";
                            let snapshot = book(data, coin, high)?;
                            if last_ws.is_some_and(|prev| snapshot.time < prev.time) {
                                *stage = "bbo non-increasing time";
                                return Err(Clock);
                            }
                            if !advances(last_ws, snapshot)? {
                                continue;
                            }
                            last_ws = Some(snapshot);
                            Some(snapshot)
                        }
                        _ => return Err(Data),
                    }
                }
                Input::Ws(_) => return Err(Transport),
            };
            let Some(snapshot) = ack.ready(incoming, initial.is_some() && awaiting_pong) else {
                continue;
            };
            if !advances(last_book, snapshot)? {
                continue;
            }
            let (low, _) = clock.bounds_ms()?;
            if snapshot.time > low {
                timeout_at(
                    deadline,
                    sleep(Duration::from_millis((snapshot.time - low) as u64)),
                )
                .await
                .map_err(|_| Clock)?;
            }
            *stage = "book closed interval";
            let bounds = clock.bounds_ms()?;
            let Some(until) = closed_until(snapshot.time, bounds)? else {
                continue;
            };
            // A fresh block also detects a close if no trade has opened the new candle.
            deadline = expires_at(Instant::now(), deadline, snapshot, bounds.1)?;
            last_book = Some(snapshot);
            rest = None;
            attempted = false;
            if last.as_ref().map(Candle::close_ms) != Some(until) {
                *stage = "closed candleSnapshot/overlap";
                let bars = match initial.take() {
                    Some(bars) => bars,
                    None => timeout_at(deadline, venue.candles(&market, OVERLAP_BARS, &clock))
                        .await
                        .map_err(|_| Transport)??,
                };
                last = Some(check_history(&bars, last.as_ref(), until)?);
                let sync = sync_tick(bars, snapshot.time, clock.bounds_ms()?)?;
                *stage = "Sync queue full";
                publish(tx, sync)?;
                if tx.max_capacity() == 1 {
                    tokio::task::yield_now().await;
                    if closed_until(snapshot.time, clock.bounds_ms()?)? != Some(until) {
                        return Err(Clock);
                    }
                }
            }
            *stage = "Book queue full";
            publish(tx, Tick::Book(snapshot))?;
            *stage = "WS live";
        };
        if rest.is_some() {
            attempted = false;
        }
        drop(rest);
        drop(refresh);
        clock = updated;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::dec;

    fn candle(start: i64) -> Value {
        json!({"t":start, "T":start+BAR_MS-1, "s":"@107", "i":"30m",
            "o":"79", "c":"80", "h":"81", "l":"78", "v":"1", "n":1})
    }

    #[test]
    fn only_transport_clock_refresh_failures_retry_with_valid_old_bounds() {
        for error in [VenueError::Transport, VenueError::RateLimit] {
            assert_eq!(
                clock_refresh_retry(error, Ok((10_000, 10_002))),
                Ok(Duration::from_secs(5))
            );
            // Expiry, rollback or wall-clock drift invalidate the original clock.
            assert_eq!(clock_refresh_retry(error, Err(Clock)), Err(Clock));
        }
        for error in [
            Data,
            Clock,
            Gap,
            VenueError::Market,
            VenueError::Account,
            VenueError::UnknownOrder,
            VenueError::MissingOrder,
            VenueError::Crossed,
        ] {
            assert_eq!(clock_refresh_retry(error, Ok((10_000, 10_002))), Err(error));
        }
    }

    #[test]
    fn acknowledgements_bind_market_and_interval() {
        let mut ack = Subscriptions::default();
        let mut data = json!({"method":"subscribe", "subscription":{"type":"candle", "coin":"@1035", "interval":"30m"}});
        assert_eq!(ack.confirm(&data, "@107"), Err(Data));
        ack.confirm(&data, "@1035").unwrap();
        assert!(ack.candle && !ack.book);
        assert!(ack.confirm(&data, "@1035").is_err());
        data["subscription"]["interval"] = json!("1h");
        assert!(Subscriptions::default().confirm(&data, "@1035").is_err());
        data["subscription"] = json!({"type":"bbo", "coin":"@1035"});
        ack.confirm(&data, "@1035").unwrap();
        assert!(ack.book);
    }

    #[test]
    fn first_book_can_arrive_before_pong() {
        let mut ack = Subscriptions::default();
        for sub in [
            json!({"type":"candle","coin":"@107","interval":"30m"}),
            json!({"type":"bbo","coin":"@107"}),
        ] {
            ack.confirm(&json!({"method":"subscribe","subscription":sub}), "@107")
                .unwrap();
        }
        let first = Book {
            time: 10_000,
            bid: dec!(67),
            ask: dec!(68),
        };
        assert_eq!(ack.ready(Some(first), true), None);
        assert_eq!(ack.ready(None, false), Some(first));
        assert_eq!(ack.ready(None, false), None);
        assert_eq!(closed_until(first.time, (15_000, 15_001)), Err(Clock));
    }

    #[test]
    fn only_fresh_two_sided_spot_books() {
        let mut v = json!({"coin":"@107", "time":10000,"bbo":[
            {"px":"79.999", "sz":"0.1", "n":1}, {"px":"80.0", "sz":"0.9", "n":2}]});
        assert_eq!(book(&v, "@107", 10001).unwrap().bid, dec!(79.999));
        assert_eq!(book(&v, "HYPE", 10001), Err(Data));
        assert_eq!(book(&v, "@107", 9999), Err(Clock));
        assert!(book(&v, "@107", 15000).is_ok());
        assert_eq!(book(&v, "@107", 15001), Err(Clock));
        for invalid in [
            json!("79"),
            json!("79.999"),
            json!("1e2"),
            json!(80),
            Value::Null,
        ] {
            v["bbo"][1]["px"] = invalid;
            assert_eq!(book(&v, "@107", 10000), Err(Data));
        }
        for invalid in [
            Value::Null,
            json!({"px":"80", "sz":"0", "n":1}),
            json!({"px":"80", "sz":"1", "n":0}),
        ] {
            v["bbo"][1] = invalid;
            assert_eq!(book(&v, "@107", 10000), Err(Data));
        }
    }

    #[test]
    fn no_future_or_boundary_ambiguity() {
        let t = BAR_MS * 3;
        assert_eq!(closed_until(t, (t - 1, t + 1)), Err(Clock));
        assert_eq!(closed_until(t - 1, (t - 1, t)), Ok(None));
        assert_eq!(closed_until(t - 1, (t, t + 1)), Ok(None));
        assert_eq!(closed_until(t, (t, t + 1)), Ok(Some(t)));
        let row = candle(t);
        assert!(candle_update(&row, "@107", t).is_ok());
        assert!(candle_update(&row, "@1035", t).is_err());
        assert!(candle_update(&row, "@107", t - 1).is_err());
        assert!(candle_update(&json!([row]), "@107", t).is_ok());
    }

    #[test]
    fn replay_requires_latest_close_and_identical_overlap() {
        let bars: Vec<_> = (1..=INITIAL_BARS as i64)
            .map(|i| Candle::deserialize(candle(i * BAR_MS)).unwrap())
            .collect();
        let t = (INITIAL_BARS as i64 + 1) * BAR_MS;
        let prev = &bars[INITIAL_BARS - 2];
        let tail = &bars[INITIAL_BARS - 2..];
        assert_eq!(
            check_history(&bars, None, t),
            check_history(tail, Some(prev), t)
        );
        assert!(check_history(&bars, None, t).is_ok());
        assert_eq!(check_history(tail, None, t), Err(Gap));
        assert_eq!(check_history(tail, Some(prev), t + BAR_MS), Err(Gap));
        let mut changed = prev.clone();
        changed.trades += 1;
        assert_eq!(check_history(tail, Some(&changed), t), Err(Gap));
    }

    fn quote(time: i64) -> Book {
        Book {
            time,
            bid: dec!(67),
            ask: dec!(68),
        }
    }

    #[test]
    fn two_sources_share_one_strict_watermark() {
        let ws = quote(10_000);
        let rest = quote(13_000);
        assert_eq!(advances(Some(ws), rest), Ok(true));
        assert_eq!(advances(Some(rest), rest), Ok(false));
        assert_eq!(advances(Some(rest), ws), Ok(false));
        assert_eq!(
            advances(
                Some(rest),
                Book {
                    bid: dec!(66),
                    ..rest
                }
            ),
            Err(Data)
        );
        assert_eq!(advances(Some(rest), quote(13_001)), Ok(true));
    }

    #[tokio::test]
    async fn pending_rest_does_not_block_ws_or_reset_on_pong() {
        use std::future::{pending, ready};
        let (send, receive) = tokio::sync::oneshot::channel();
        let mut request = Some(Box::pin(async { receive.await.unwrap() }));
        for msg in [
            Message::text(r#"{"channel":"pong"}"#),
            Message::text(r#"{"channel":"bbo"}"#),
        ] {
            let event = next_input(ready(Some(Ok(msg.clone()))), &mut request);
            tokio::pin!(event);
            assert!(
                matches!(futures_util::poll!(&mut event), std::task::Poll::Ready(Ok(Input::Ws(frame))) if frame == msg)
            );
        }
        let fresh = quote(13_000);
        send.send(Ok(fresh)).unwrap();
        assert!(
            matches!(next_input(pending(), &mut request).await, Ok(Input::Rest(Ok(b))) if b == fresh)
        );
        assert!(request.is_none());
    }

    #[test]
    fn hard_deadline_includes_transit_and_cannot_be_revived() {
        let now = Instant::now();
        let first = expires_at(now, now + BOOK_TTL, quote(10_000), 11_500).unwrap();
        assert_eq!(first - now, Duration::from_millis(3500));
        assert_eq!(expires_at(first, first, quote(14_999), 15_000), Err(Clock));
        assert_eq!(expires_at(now, first, quote(10_000), 15_000), Err(Clock));
        assert_eq!(expires_at(now, first, quote(11_501), 11_500), Err(Clock));
        assert!(expires_at(now, first, quote(11_499), 11_500).unwrap() > first);
    }

    #[test]
    fn sync_uses_publish_time_upper_bound_in_the_same_interval() {
        let close = 3 * BAR_MS;
        let bars = || vec![Candle::deserialize(candle(close - BAR_MS)).unwrap()];
        assert!(
            matches!(sync_tick(bars(), close, (close + 2, close + 35)), Ok(Tick::Sync(_, at)) if at == close + 35)
        );
        assert!(matches!(
            sync_tick(bars(), close, (close + 5_000, close + 5_001)),
            Err(Clock)
        ));
        let next = close + BAR_MS;
        assert!(matches!(
            sync_tick(bars(), next - 2, (next - 1, next)),
            Err(Clock)
        ));
        assert!(matches!(
            sync_tick(bars(), next, (next, next + 2)),
            Err(Clock)
        ));
    }

    #[tokio::test]
    async fn overflow_waits_for_offline_barrier_before_reconnect() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        publish(&tx, Tick::Sync(vec![], 0)).unwrap();
        assert_eq!(publish(&tx, Tick::Sync(vec![], 0)), Err(Gap));
        let barrier = offline(&tx);
        tokio::pin!(barrier);
        assert!(futures_util::poll!(&mut barrier).is_pending());
        assert!(matches!(rx.try_recv(), Ok(Tick::Sync(..))));
        assert!(barrier.await);
        assert!(matches!(rx.try_recv(), Ok(Tick::Offline)));
        drop(rx);
        assert!(!offline(&tx).await);
    }
}
