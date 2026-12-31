//! Display-only candles. Independent TTL, no account client or execution state.

use crate::Api;
use crate::Result;
use axum::{
    Json, Router,
    extract::{Query, State},
    http::StatusCode,
    routing::get,
};
use grid_engine::{candle::Candle, market::Network};
use grid_view as view;
use serde::Deserialize;
use serde_json::json;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

const LIMIT: usize = view::SNAPSHOT_WINDOW;
const INTERVALS: [(&str, i64); 4] = [
    ("1m", 60_000),
    ("30m", grid_engine::BAR_MS),
    ("1h", grid_engine::HOUR_MS),
    ("1d", 24 * grid_engine::HOUR_MS),
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueryInterval {
    interval: String,
}

const FAILURE_RETRY: Duration = Duration::from_secs(5);

#[derive(Default)]
struct CachedCandles {
    success: Option<(Instant, Vec<Candle>)>,
    retry_at: Option<Instant>,
}
type Cache = tokio::sync::Mutex<CachedCandles>;

struct Online {
    client: reqwest::Client,
    endpoint: String,
    coin: String,
    cache: [Cache; INTERVALS.len()],
}

impl Online {
    fn new((network, coin): (Network, String)) -> Result<Self> {
        let endpoint = format!("{}/info", network.api_origin());
        Ok(Self {
            client: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(6))
                .build()?,
            endpoint,
            coin,
            cache: Default::default(),
        })
    }
}

fn validate(
    mut rows: Vec<Candle>,
    coin: &str,
    period: (&str, i64),
    until: i64,
) -> Api<Vec<Candle>> {
    let latest_close = until.saturating_add(period.1);
    if rows.iter().enumerate().any(|(i, b)| {
        b.validate_frame(coin, period, latest_close).is_err()
            || (i > 0 && rows[i - 1].end >= b.start)
    }) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    if rows.last().is_some_and(|bar| bar.close_ms() > until) {
        rows.pop();
    }
    if rows.is_empty() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    rows.drain(..rows.len().saturating_sub(LIMIT));
    Ok(rows)
}

async fn candles(
    State(market): State<Option<Arc<Online>>>,
    Query(query): Query<QueryInterval>,
) -> Api<Json<Vec<Candle>>> {
    let slot = INTERVALS
        .iter()
        .position(|&(name, _)| name == query.interval)
        .ok_or(StatusCode::BAD_REQUEST)?;
    let (interval, width) = INTERVALS[slot];
    let market = market.ok_or(StatusCode::NOT_FOUND)?;
    // Concurrent reads of one period share a fetch without blocking the other periods.
    let mut cache = market.cache[slot].lock().await;
    let ttl = Duration::from_secs(if interval == "1m" { 15 } else { 60 });
    if let Some((_, rows)) = cache.success.as_ref().filter(|(at, _)| at.elapsed() < ttl) {
        return Ok(Json(rows.clone()));
    }
    if cache.retry_at.is_some_and(|at| Instant::now() < at) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let result: Api<Vec<Candle>> = async {
        let now = grid_engine::unix_ms().ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        let until = now / width * width;
        let request = json!({"type":"candleSnapshot","req":{
            "coin":market.coin,"interval":interval,
            "startTime":until - LIMIT as i64 * width,"endTime":until - 1
        }});
        let response = market
            .client
            .post(&market.endpoint)
            .json(&request)
            .send()
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        if response.status() != StatusCode::OK {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let rows = response
            .json::<Vec<Candle>>()
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        let rows = validate(rows, &market.coin, INTERVALS[slot], until)?;
        Ok(rows)
    }
    .await;
    match result {
        Ok(rows) => {
            cache.success = Some((Instant::now(), rows.clone()));
            cache.retry_at = None;
            Ok(Json(rows))
        }
        Err(error) => {
            cache.retry_at = Some(Instant::now() + FAILURE_RETRY);
            Err(error)
        }
    }
}

pub(crate) fn routes(market: Option<(Network, String)>) -> Result<Router> {
    let state = market.map(Online::new).transpose()?.map(Arc::new);
    Ok(Router::new()
        .route("/v1/candles", get(candles))
        .with_state(state))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Body,
        handler::Handler,
        http::{HeaderMap, Request, header},
        routing::post,
    };
    use serde_json::Value;

    #[tokio::test]
    async fn invalid_queries_and_offline_candles_never_need_a_client() {
        for (query, expected) in [
            ("interval=5m", StatusCode::BAD_REQUEST),
            ("interval=1H", StatusCode::BAD_REQUEST),
            ("interval=1m&coin=other", StatusCode::BAD_REQUEST),
            ("interval=1m&interval=1h", StatusCode::BAD_REQUEST),
            ("", StatusCode::BAD_REQUEST),
            ("interval=1m", StatusCode::NOT_FOUND),
            ("interval=30m", StatusCode::NOT_FOUND),
            ("interval=1h", StatusCode::NOT_FOUND),
            ("interval=1d", StatusCode::NOT_FOUND),
        ] {
            let request = Request::builder()
                .uri(format!("/v1/candles?{query}"))
                .body(Body::empty())
                .unwrap();
            assert_eq!(candles.call(request, None).await.status(), expected);
        }
    }

    #[tokio::test]
    async fn public_request_is_cached_until_expiry_and_bad_responses_fail_closed() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut market = Online::new((Network::Mainnet, "@107".into())).unwrap();
        market.endpoint = format!("http://{}/info", listener.local_addr().unwrap());
        let market = Arc::new(market);
        let (tx, mut calls) = tokio::sync::mpsc::channel(4);
        let upstream = Router::new().route(
            "/info",
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let tx = tx.clone();
                async move {
                    tx.send((headers, body.clone())).await.unwrap();
                    let mut row = grid_engine::simulation::synthetic(0);
                    row.interval = "1m".into();
                    row.end = body["req"]["endTime"].as_i64().unwrap();
                    row.start = row.end - 59_999;
                    if body["req"]["interval"] == "1m" {
                        Json(json!([row]))
                    } else {
                        Json(json!({"error":"unavailable"}))
                    }
                }
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, upstream).await });
        let read = |interval: &str| {
            candles(
                State(Some(market.clone())),
                Query(QueryInterval {
                    interval: interval.into(),
                }),
            )
        };
        let first = read("1m").await.unwrap().0;
        let (headers, body) = calls.try_recv().unwrap();
        assert!(
            !headers.contains_key(header::AUTHORIZATION) && !headers.contains_key(header::COOKIE)
        );
        let end = body["req"]["endTime"].as_i64().unwrap();
        assert_eq!((end + 1) % 60_000, 0);
        assert_eq!(
            body,
            json!({"type":"candleSnapshot", "req":{
                "coin":"@107", "interval":"1m", "startTime":end + 1 - 160 * 60_000, "endTime":end
            }})
        );
        assert_eq!(read("1m").await.unwrap().0, first);
        assert!(calls.try_recv().is_err());
        market.cache[0].lock().await.success.as_mut().unwrap().0 -= Duration::from_secs(15);
        assert_eq!(read("1m").await.unwrap().0.len(), 1);
        assert!(calls.try_recv().is_ok());
        assert_eq!(
            read("1h").await.unwrap_err(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        task.abort();
    }

    #[tokio::test]
    async fn concurrent_failures_share_a_retry_window_and_recover_without_stale_rows() {
        use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut market = Online::new((Network::Mainnet, "@107".into())).unwrap();
        market.endpoint = format!("http://{}/info", listener.local_addr().unwrap());
        let market = Arc::new(market);
        let mode = Arc::new(AtomicU8::new(2));
        let calls = Arc::new(AtomicUsize::new(0));
        let upstream = Router::new().route(
            "/info",
            post({
                let mode = mode.clone();
                let calls = calls.clone();
                move |Json(body): Json<Value>| {
                    let mode = mode.clone();
                    let calls = calls.clone();
                    async move {
                        calls.fetch_add(1, Ordering::Relaxed);
                        match mode.load(Ordering::Relaxed) {
                            0 => (
                                StatusCode::SERVICE_UNAVAILABLE,
                                Json(json!({"error":"offline"})),
                            ),
                            1 => (StatusCode::OK, Json(json!({"malformed":true}))),
                            _ => {
                                let mut row = grid_engine::simulation::synthetic(0);
                                row.interval = "1m".into();
                                row.end = body["req"]["endTime"].as_i64().unwrap();
                                row.start = row.end - 59_999;
                                (StatusCode::OK, Json(json!([row])))
                            }
                        }
                    }
                }
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, upstream).await });
        let read = || {
            candles(
                State(Some(market.clone())),
                Query(QueryInterval {
                    interval: "1m".into(),
                }),
            )
        };
        assert_eq!(read().await.unwrap().0.len(), 1);
        market.cache[0].lock().await.success.as_mut().unwrap().0 -= Duration::from_secs(15);
        mode.store(0, Ordering::Relaxed);
        let replies = tokio::join!(read(), read(), read(), read());
        for reply in [replies.0, replies.1, replies.2, replies.3] {
            assert_eq!(reply.unwrap_err(), StatusCode::SERVICE_UNAVAILABLE);
        }
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        // The other chart periods have independent retry windows.
        assert!(market.cache[1].lock().await.retry_at.is_none());
        // Expire only the retry window. The stale successful rows remain unusable.
        market.cache[0].lock().await.retry_at = Some(Instant::now());
        mode.store(1, Ordering::Relaxed);
        assert_eq!(read().await.unwrap_err(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(read().await.unwrap_err(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(calls.load(Ordering::Relaxed), 3);
        mode.store(2, Ordering::Relaxed);
        assert_eq!(read().await.unwrap_err(), StatusCode::SERVICE_UNAVAILABLE);
        market.cache[0].lock().await.retry_at = Some(Instant::now());
        let recovered = read().await.unwrap().0;
        assert_eq!(recovered.len(), 1);
        assert_eq!(read().await.unwrap().0, recovered);
        assert_eq!(calls.load(Ordering::Relaxed), 4);
        assert!(market.cache[0].lock().await.retry_at.is_none());
        task.abort();
    }

    #[test]
    fn validation_accepts_all_chart_intervals_and_only_returns_closed_rows() {
        for (interval, width) in INTERVALS {
            let start = 1_800_000_000_000 / width * width;
            let rows: Vec<_> = (0..3)
                .map(|i| {
                    let mut bar = grid_engine::simulation::synthetic(i);
                    bar.interval = interval.into();
                    bar.start = start + i as i64 * width;
                    bar.end = bar.start + width - 1;
                    bar
                })
                .collect();
            let until = start + 2 * width;
            let result = validate(rows.clone(), "@107", (interval, width), until).unwrap();
            assert_eq!(result, rows[..2]);
            assert!(result.iter().all(|bar| bar.close_ms() <= until));
        }
    }
    #[test]
    fn validation_rejects_malformed_reordered_and_duplicate_rows() {
        let rows: Vec<_> = (0..162).map(grid_engine::simulation::synthetic).collect();
        let until = rows.last().unwrap().close_ms();
        let valid = validate(rows.clone(), "@107", INTERVALS[1], until).unwrap();
        assert_eq!(valid.len(), LIMIT);
        assert_eq!(valid[0], rows[2]);
        assert!(validate(rows.clone(), "other", INTERVALS[1], until).is_err());
        assert!(validate(rows.clone(), "@107", INTERVALS[2], until).is_err());
        let closed = validate(rows.clone(), "@107", INTERVALS[1], until - 1_800_000).unwrap();
        assert_eq!(closed.last(), rows.get(160));
        assert!(validate(rows.clone(), "@107", INTERVALS[1], until - 3_600_000).is_err());
        for field in ["o", "h", "l", "c", "v"] {
            let mut value = serde_json::to_value(&rows).unwrap();
            value[0][field] = json!("0");
            assert!(
                validate(
                    serde_json::from_value(value).unwrap(),
                    "@107",
                    INTERVALS[1],
                    until
                )
                .is_err()
            );
        }
        let mut reordered = rows.clone();
        reordered.swap(0, 1);
        assert!(validate(reordered, "@107", INTERVALS[1], until).is_err());
        let mut duplicate = rows.clone();
        duplicate[1] = duplicate[0].clone();
        assert!(validate(duplicate, "@107", INTERVALS[1], until).is_err());
        let mut malformed = rows;
        malformed[0].end += 1;
        assert!(validate(malformed, "@107", INTERVALS[1], until).is_err());
    }
}
