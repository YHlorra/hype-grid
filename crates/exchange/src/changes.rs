//! Account notifications are hints only. No order or balance is ever accepted
//! from this stream. A separate socket cannot stall the public book.
use grid_engine::market::Network;
use serde_json::json;
use std::time::{Duration, Instant};
use tokio::{
    sync::mpsc,
    time::{sleep, timeout},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};

const CHANNELS: [&str; 3] = ["userFills", "orderUpdates", "userNonFundingLedgerUpdates"];
const HEARTBEAT: Duration = Duration::from_secs(20);

fn changed(frame: &Value, user: &str, coin: &str) -> bool {
    let data = &frame["data"];
    if data.get("isSnapshot") == Some(&Value::Bool(true)) {
        return false;
    }
    if frame["channel"] == "orderUpdates" {
        // One user per socket. An open notification for our own new order
        // must not trigger a chain of new placements.
        return data.as_array().is_some_and(|rows| {
            rows.iter().any(|row| {
                row["order"]["coin"] == coin && row["status"].as_str().is_some_and(|s| s != "open")
            })
        });
    }
    if !data["user"]
        .as_str()
        .is_some_and(|id| id.eq_ignore_ascii_case(user))
    {
        return false;
    }
    match frame["channel"].as_str() {
        Some("userFills") => data["fills"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|f| f["coin"] == coin)),
        Some("userNonFundingLedgerUpdates") => data
            .get("nonFundingLedgerUpdates")
            .or_else(|| data.get("updates"))
            .and_then(Value::as_array)
            .is_some_and(|v| !v.is_empty()),
        _ => false,
    }
}

async fn session(network: Network, user: &str, coin: &str, tx: &mpsc::Sender<()>) -> Result<()> {
    let url = network.ws_url();
    let config = WebSocketConfig::default()
        .max_frame_size(Some(2 * 1024 * 1024))
        .max_message_size(Some(2 * 1024 * 1024));
    let mut ws = timeout(Duration::from_secs(10), async {
        let (mut ws, _) = connect_async_with_config(url, Some(config), true).await?;
        for kind in CHANNELS {
            let subscription = json!({"type":kind,"user":user});
            ws.send(Message::text(
                json!({"method":"subscribe","subscription":subscription}).to_string(),
            ))
            .await?;
        }
        Ok::<_, tokio_tungstenite::tungstenite::Error>(ws)
    })
    .await??;
    listen(&mut ws, user, coin, tx).await
}

async fn listen<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    ws: &mut tokio_tungstenite::WebSocketStream<S>,
    user: &str,
    coin: &str,
    tx: &mpsc::Sender<()>,
) -> Result<()> {
    let mut ack = [false; CHANNELS.len()];
    let mut pong = true;
    let deadline = sleep(Duration::from_secs(10));
    tokio::pin!(deadline);
    let mut ping = tokio::time::interval(HEARTBEAT);
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let message = tokio::select! {
            _ = &mut deadline, if !ack.iter().all(|a| *a) => return Err("account subscription timeout".into()),
            _ = ping.tick() => {
                if !pong { return Err("account notification timeout".into()); }
                timeout(Duration::from_secs(4), ws.send(Message::text(r#"{"method":"ping"}"#))).await??;
                pong = false;
                continue;
            }
            message = ws.next() => message.ok_or("account notification closed")??,
        };
        let text = match message {
            Message::Text(text) => text,
            Message::Ping(_) | Message::Pong(_) => continue,
            _ => return Err("unexpected account frame".into()),
        };
        let frame: Value = serde_json::from_str(&text)?;
        let channel = frame["channel"].as_str().ok_or("missing channel")?;
        if channel == "pong" {
            pong = true;
            continue;
        }
        let data = &frame["data"];
        if channel == "subscriptionResponse" {
            let sub = &data["subscription"];
            let i = CHANNELS
                .iter()
                .position(|kind| sub["type"] == *kind)
                .ok_or("unexpected subscription")?;
            if data["method"] != "subscribe"
                || !sub["user"]
                    .as_str()
                    .is_some_and(|id| id.eq_ignore_ascii_case(user))
                || ack[i]
            {
                return Err("wrong account subscription".into());
            }
            ack[i] = true;
            if ack.iter().all(|v| *v) {
                eprintln!("account notifications ready: subscriptions={}", ack.len());
            }
            continue;
        }
        let i = CHANNELS
            .iter()
            .position(|kind| channel == *kind)
            .ok_or("unexpected account response")?;
        if !ack[i] {
            return Err("unacknowledged account stream".into());
        }
        if changed(&frame, user, coin) {
            // One outstanding invalidation covers any burst. A full
            // REST audit still runs on the ordinary fallback schedule.
            let _ = tx.try_send(());
        }
    }
}

pub async fn stream(network: Network, user: String, coin: String, tx: mpsc::Sender<()>) {
    let mut retry = 5;
    loop {
        let start = Instant::now();
        tokio::select! {
            _=tx.closed()=>return,
            _=session(network,&user,&coin,&tx)=>{}
        }
        // Never log account payloads or transport errors containing them.
        eprintln!("account notifications offline; scheduled reconciliation remains active");
        if start.elapsed() >= Duration::from_secs(60) {
            retry = 5;
        }
        tokio::select! {
            _=tx.closed()=>return,
            _=sleep(Duration::from_secs(retry))=>{}
        }
        retry = (2 * retry).min(60);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_new_account_changes_trigger_a_read() {
        let mut frame = json!({"channel":"userFills","data":{"user":"OWNER","fills":[{"coin":"@107"}],"isSnapshot":true}});
        let check = |v: &Value| changed(v, "owner", "@107");
        assert!(!check(&frame));
        frame["data"]["isSnapshot"] = json!(false);
        assert!(check(&frame));
        assert!(!changed(&frame, "other", "@107"));
        assert!(!changed(&frame, "owner", "@99"));
        let mut orders =
            json!({"channel":"orderUpdates","data":[{"order":{"coin":"@107"},"status":"open"}]});
        assert!(!check(&orders));
        orders["data"][0]["status"] = json!("canceled");
        assert!(check(&orders));
        assert!(check(
            &json!({"channel":"userNonFundingLedgerUpdates","data":{"user":"owner","nonFundingLedgerUpdates":[{"time":1}]}})
        ));
        assert!(!check(
            &json!({"channel":"userNonFundingLedgerUpdates","data":{"user":"other","updates":[{}]}})
        ));
    }

    #[tokio::test]
    async fn websocket_checks_identity_and_coalesces_bursts_before_disconnect() {
        use tokio_tungstenite::{WebSocketStream, tungstenite::protocol::Role};
        for valid in [false, true] {
            let (a, b) = tokio::io::duplex(16384);
            let mut client = WebSocketStream::from_raw_socket(a, Role::Client, None).await;
            let mut server = WebSocketStream::from_raw_socket(b, Role::Server, None).await;
            let (tx, mut rx) = mpsc::channel(1);
            for kind in CHANNELS {
                let ack = json!({"channel":"subscriptionResponse","data":{"method":"subscribe",
                  "subscription":{"type":kind,"user":if valid {"owner"}else{"other"}}}});
                server.send(Message::text(ack.to_string())).await.unwrap();
            }
            for i in 0..12 {
                let update = json!({"channel":"userFills","data":{"user":"owner","isSnapshot":i==0,"fills":[{"coin":"@107","tid":i}]}});
                server
                    .send(Message::text(update.to_string()))
                    .await
                    .unwrap();
            }
            server.close(None).await.unwrap();
            let result = timeout(
                Duration::from_secs(2),
                listen(&mut client, "owner", "@107", &tx),
            )
            .await
            .unwrap();
            assert!(result.is_err());
            assert_eq!(rx.try_recv().is_ok(), valid);
            assert!(rx.try_recv().is_err());
        }
    }
}
