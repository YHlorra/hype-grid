use super::{Options, Result, Run, frames, view};
use axum::{
    Json, Router,
    extract::{Query, Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{
        IntoResponse, Response, Sse,
        sse::{Event, KeepAlive},
    },
    routing::get,
};
use hype_grid::{candle::Candle, market::Network, store::SnapshotReader};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::watch;
use tokio_stream::{StreamExt, wrappers::WatchStream};

type Api<T> = std::result::Result<T, StatusCode>;

/// Public chart data uses its own client and never receives execution or account state.
mod candles_api {
    use super::*;
    use rust_decimal::Decimal;
    use std::time::{SystemTime, UNIX_EPOCH};

    const LIMIT: usize = view::SNAPSHOT_WINDOW;
    const INTERVALS: [(&str, i64); 4] = [
        ("1m", 60_000),
        ("30m", hype_grid::BAR_MS),
        ("1h", hype_grid::HOUR_MS),
        ("1d", 24 * hype_grid::HOUR_MS),
    ];

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct QueryInterval {
        interval: String,
    }

    type Cache = tokio::sync::Mutex<Option<(Instant, Vec<Candle>)>>;

    struct Online {
        client: reqwest::Client,
        endpoint: String,
        coin: String,
        cache: [Cache; INTERVALS.len()],
    }

    impl Online {
        fn new((network, coin): (Network, String)) -> Result<Self> {
            let endpoint = match network {
                Network::Mainnet => "https://api.hyperliquid.xyz/info",
                Network::Testnet => "https://api.hyperliquid-testnet.xyz/info",
            };
            Ok(Self {
                client: reqwest::Client::builder()
                    .no_proxy()
                    .redirect(reqwest::redirect::Policy::none())
                    .timeout(Duration::from_secs(6))
                    .build()?,
                endpoint: endpoint.into(),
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
        let (interval, width) = period;
        if rows.iter().enumerate().any(|(i, b)| {
            b.market != coin
                || b.interval != interval
                || b.start <= 0
                || b.start % width != 0
                || b.start.checked_add(width) != b.end.checked_add(1)
                || b.end == i64::MAX
                || b.close_ms() > until.saturating_add(width)
                || b.trades == 0
                || [b.open, b.high, b.low, b.close, b.volume]
                    .iter()
                    .any(|v| *v <= Decimal::ZERO)
                || b.low > b.open.min(b.close)
                || b.high < b.open.max(b.close)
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
        if let Some((_, rows)) = cache.as_ref().filter(|(at, _)| at.elapsed() < ttl) {
            return Ok(Json(rows.clone()));
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|d| i64::try_from(d.as_millis()).ok())
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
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
        *cache = Some((Instant::now(), rows.clone()));
        Ok(Json(rows))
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
            http::{HeaderMap, Request},
            routing::post,
        };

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
                        let mut row = hype_grid::simulation::synthetic(0);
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
                !headers.contains_key(header::AUTHORIZATION)
                    && !headers.contains_key(header::COOKIE)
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
            market.cache[0].lock().await.as_mut().unwrap().0 -= Duration::from_secs(15);
            assert_eq!(read("1m").await.unwrap().0.len(), 1);
            assert!(calls.try_recv().is_ok());
            assert_eq!(
                read("1h").await.unwrap_err(),
                StatusCode::SERVICE_UNAVAILABLE
            );
            task.abort();
        }

        #[test]
        fn validation_accepts_all_chart_intervals_and_only_returns_closed_rows() {
            for (interval, width) in INTERVALS {
                let start = 1_800_000_000_000 / width * width;
                let rows: Vec<_> = (0..3)
                    .map(|i| {
                        let mut bar = hype_grid::simulation::synthetic(i);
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
            let rows: Vec<_> = (0..162).map(hype_grid::simulation::synthetic).collect();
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
}

pub(super) use candles_api::routes as candle_routes;

#[derive(Clone)]
struct ReadModel {
    reader: Arc<Mutex<SnapshotReader>>,
    warm: Arc<Vec<Candle>>,
    latest: watch::Receiver<Arc<Value>>,
}
impl ReadModel {
    async fn read<T: Send + 'static>(
        &self,
        before: u64,
        n: usize,
        decode: impl FnOnce(Vec<(u64, Vec<u8>)>) -> Result<T> + Send + 'static,
    ) -> Api<T> {
        let db = self.reader.clone();
        tokio::task::spawn_blocking(move || {
            let rows = db
                .lock()
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
                .history(before, n)
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
            decode(rows).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
        })
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Point {
    pub seq: Option<u64>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Page {
    pub before: Option<u64>,
    limit: Option<usize>,
}
impl Page {
    const DEFAULT_LIMIT: usize = 100;
    const MAX_LIMIT: usize = 200;

    pub fn size(&self) -> Api<usize> {
        let n = self.limit.unwrap_or(Self::DEFAULT_LIMIT);
        (1..=Self::MAX_LIMIT)
            .contains(&n)
            .then_some(n)
            .ok_or(StatusCode::BAD_REQUEST)
    }
}
async fn snapshot(State(data): State<ReadModel>, Query(point): Query<Point>) -> Api<Response> {
    let Some(seq) = point.seq else {
        return Ok(Json(&**data.latest.borrow()).into_response());
    };
    if seq == 0 || seq >= i64::MAX as u64 {
        return Err(StatusCode::BAD_REQUEST);
    }
    let history = data.read(seq + 1, view::SNAPSHOT_WINDOW, frames).await?;
    if history.last().map(|f| f.summary.seq) != Some(seq) {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(Json(view::snapshot(&history, &data.warm).ok_or(StatusCode::NOT_FOUND)?).into_response())
}
fn summaries(rows: Vec<(u64, Vec<u8>)>) -> Result<Vec<view::Summary>> {
    // The history list needs no order, fill, fund or chart objects.
    #[derive(Deserialize)]
    struct Header {
        summary: view::Summary,
    }
    rows.into_iter()
        .map(|(seq, raw)| {
            let Header { summary } = serde_json::from_slice(&raw)?;
            if summary.seq != seq {
                return Err("snapshot sequence mismatch".into());
            }
            Ok(summary)
        })
        .collect()
}

async fn history(State(data): State<ReadModel>, Query(page): Query<Page>) -> Api<Response> {
    let n = page.size()?;
    let rows = data
        .read(page.before.unwrap_or(u64::MAX), n, summaries)
        .await?;
    Ok(Json(rows).into_response())
}
async fn events(State(data): State<ReadModel>) -> Response {
    event_stream(WatchStream::new(data.latest).filter_map(|v| v["seq"].as_u64()))
}

pub(super) fn event_stream(
    updates: impl tokio_stream::Stream<Item = u64> + Send + 'static,
) -> Response {
    let stream = updates.map(|seq| {
        Ok::<_, Infallible>(
            Event::default()
                .id(seq.to_string())
                .data(json!({"seq":seq}).to_string()),
        )
    });
    Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(12)))
        .into_response()
}
#[cfg(feature = "ui")]
fn assets(router: Router) -> Router {
    async fn index() -> impl IntoResponse {
        axum::response::Html(include_str!("../web/dist/index.html"))
    }
    async fn embed(uri: axum::http::Uri) -> impl IntoResponse {
        let mut target = String::from("../embed");
        if let Some(query) = uri.query() {
            target.push('?');
            target.push_str(query);
        }
        axum::response::Redirect::temporary(&target)
    }
    router
        .route("/", get(index))
        .route("/embed", get(index))
        .route("/embed/", get(embed))
        .route(
            "/assets/app.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("../web/dist/assets/app.js"),
                )
            }),
        )
        .route(
            "/assets/app.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
                    include_str!("../web/dist/assets/app.css"),
                )
            }),
        )
}
#[cfg(not(feature = "ui"))]
fn assets(router: Router) -> Router {
    router.route("/",get(|| async {"HYPE Grid API · GET /v1/snapshot · GET /v1/events · build with --features ui for the terminal"}))
}
pub(super) fn routes(api: Router, host: String, auth: Option<[u8; 32]>, hosted: bool) -> Router {
    let api = api.route(
        "/licenses",
        get(|| async { include_str!("../THIRD_PARTY_NOTICES.txt") }),
    );
    // Never install terminal routes in a workbench, even in a full UI build.
    let router = if hosted { api } else { assets(api) };
    router.layer(middleware::from_fn_with_state((host, auth), local))
}

pub(super) async fn local(
    State((host, auth)): State<(String, Option<[u8; 32]>)>,
    req: Request,
    next: Next,
) -> Response {
    let headers = req.headers();
    let origin = format!("http://{host}");
    if headers.get(header::HOST).and_then(|v| v.to_str().ok()) != Some(&host)
        || headers
            .get_all(header::ORIGIN)
            .iter()
            .any(|v| v != origin.as_str())
        || (auth.is_some()
            && headers
                .get("sec-fetch-site")
                .is_some_and(|v| v != "same-origin" && v != "none"))
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Some(expected) = auth {
        let valid = headers
            .get(header::AUTHORIZATION)
            .is_some_and(|value| Sha256::digest(value.as_bytes()).as_slice() == expected);
        if !valid {
            return (
                StatusCode::UNAUTHORIZED,
                [
                    (header::WWW_AUTHENTICATE, "Basic realm=\"HYPE Grid\""),
                    (header::CACHE_CONTROL, "no-store"),
                ],
            )
                .into_response();
        }
    }
    let mut r = next.run(req).await;
    let h = r.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    let policy = if auth.is_some() {
        h.insert(
            "cross-origin-resource-policy",
            HeaderValue::from_static("same-origin"),
        );
        "default-src 'self'; img-src 'self' data:; style-src 'self' 'unsafe-inline'; frame-ancestors 'self'; object-src 'none'; base-uri 'none'; form-action 'none'"
    } else {
        "default-src 'self'; img-src 'self' data:; style-src 'self' 'unsafe-inline'; frame-ancestors 'self' http://127.0.0.1:*; object-src 'none'; base-uri 'none'"
    };
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(policy),
    );
    r
}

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
    let state = ReadModel {
        reader: Arc::new(Mutex::new(reader)),
        warm: Arc::new(run.warm.clone()),
        latest,
    };
    let api = Router::new()
        .route("/v1/snapshot", get(snapshot))
        .route("/v1/history", get(history))
        .route("/v1/events", get(events))
        .with_state(state)
        .merge(candle_routes(
            stream.as_ref().map(|_| (Network::Mainnet, "@107".into())),
        )?);
    let app = routes(api, host.clone(), None, opt.hosted);
    let mode = if stream.is_some() {
        "paper"
    } else {
        "simulation"
    };
    if opt.hosted {
        crate::announce(&host, mode, run.seq)?;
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
        r=axum::serve(listener,app)=>r?,
        r=runner=>r?,
        r=tokio::signal::ctrl_c()=>r?,
    }
    Ok(())
}

#[cfg(all(test, feature = "ui"))]
mod tests {
    use super::*;

    #[test]
    fn history_matches_the_stored_summary_and_rejects_sequence_mismatches() {
        use hype_grid::{
            WARMUP,
            simulation::{Assumption, Simulation, synthetic},
        };
        let mut engine = Simulation::demo(Assumption::Normal);
        for i in 0..WARMUP {
            engine.advance(synthetic(i as u64)).unwrap();
        }
        let changes = engine.advance(synthetic(WARMUP as u64)).unwrap().unwrap();
        let frame = view::Frame::project(&engine, &changes, 1, "test").unwrap();
        let raw = serde_json::to_vec(&frame).unwrap();
        assert_eq!(
            json!(summaries(vec![(1, raw.clone())]).unwrap()),
            json!([frame.summary])
        );
        assert!(summaries(vec![(2, raw)]).is_err());
        assert!(summaries(vec![(1, b"{}".to_vec())]).is_err());
    }

    #[tokio::test]
    async fn embed_redirect_preserves_proxy_prefix_query_and_assets() {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        for prefix in ["", "/proxy/hype-grid/ui"] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let host = listener.local_addr().unwrap().to_string();
            let app = routes(Router::new(), host.clone(), None, false);
            let app = if prefix.is_empty() {
                app
            } else {
                Router::new().nest(prefix, app)
            };
            let task = tokio::spawn(async move { axum::serve(listener, app).await });
            let url = reqwest::Url::parse(&format!("http://{host}{prefix}/embed/?view=live&seq=7"))
                .unwrap();
            let response = client.get(url.clone()).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
            let target = response.headers()[header::LOCATION].to_str().unwrap();
            assert_eq!(target, "../embed?view=live&seq=7");
            let canonical = url.join(target).unwrap();
            assert_eq!(canonical.path(), format!("{prefix}/embed"));
            let response = client.get(canonical.clone()).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert!(
                response.headers()[header::CONTENT_SECURITY_POLICY]
                    .to_str()
                    .unwrap()
                    .contains("base-uri 'none'")
            );
            let html = response.text().await.unwrap();
            for asset in ["./assets/app.js", "./assets/app.css"] {
                assert!(html.contains(asset));
                let response = client
                    .get(canonical.join(asset).unwrap())
                    .send()
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::OK);
            }
            task.abort();
        }
    }
}
