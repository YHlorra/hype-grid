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
use hype_grid::{candle::Candle, store::Store};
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
#[derive(Clone)]
struct ReadModel {
    reader: Arc<Mutex<Store>>,
    warm: Arc<Vec<Candle>>,
    latest: watch::Receiver<Arc<Value>>,
}
impl ReadModel {
    async fn read(&self, before: u64, n: usize) -> Api<Vec<view::Frame>> {
        let db = self.reader.clone();
        tokio::task::spawn_blocking(move || {
            let locked = db.lock().map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
            frames(&locked, before, n).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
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
    let history = data.read(seq + 1, view::SNAPSHOT_WINDOW).await?;
    if history.last().map(|f| f.summary.seq) != Some(seq) {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(Json(view::snapshot(&history, &data.warm).ok_or(StatusCode::NOT_FOUND)?).into_response())
}
async fn history(State(data): State<ReadModel>, Query(page): Query<Page>) -> Api<Response> {
    let n = page.size()?;
    let frames = data.read(page.before.unwrap_or(u64::MAX), n).await?;
    Ok(Json(frames.into_iter().map(|f| f.summary).collect::<Vec<_>>()).into_response())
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
pub(super) fn routes(api: Router, host: String, auth: Option<[u8; 32]>) -> Router {
    let api = api.route(
        "/licenses",
        get(|| async { include_str!("../THIRD_PARTY_NOTICES.txt") }),
    );
    assets(api).layer(middleware::from_fn_with_state((host, auth), local))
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
    let reader = Store::open(&run.path, &run.key)?;
    let state = ReadModel {
        reader: Arc::new(Mutex::new(reader)),
        warm: Arc::new(run.warm.clone()),
        latest,
    };
    let api = Router::new()
        .route("/v1/snapshot", get(snapshot))
        .route("/v1/history", get(history))
        .route("/v1/events", get(events))
        .with_state(state);
    let app = routes(api, host.clone(), None);
    println!(
        "HYPE Grid | {} | http://{host}/ | seq={} | ready_ms={:.2}",
        if stream.is_some() {
            "paper"
        } else {
            "simulation"
        },
        run.seq,
        start.elapsed().as_secs_f64() * 1000.
    );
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

    #[tokio::test]
    async fn embed_redirect_preserves_proxy_prefix_query_and_assets() {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        for prefix in ["", "/proxy/hype-grid/ui"] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let host = listener.local_addr().unwrap().to_string();
            let app = routes(Router::new(), host.clone(), None);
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
