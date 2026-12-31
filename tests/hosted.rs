//! One binary, two presentations, identical public data and no live account.
#![cfg(feature = "app")]

use reqwest::StatusCode;
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
    time::timeout,
};

const APP: &str = env!("CARGO_BIN_EXE_hype-grid");
const LIMIT: Duration = Duration::from_secs(20);

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let mut id = [0u8; 8];
        getrandom::fill(&mut id).unwrap();
        let dir = std::env::temp_dir().join(format!("hype-grid-hosted-{}", u64::from_le_bytes(id)));
        std::fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn command(root: &Path) -> Command {
    let mut cmd = Command::new(APP);
    cmd.current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    cmd
}

#[tokio::test]
async fn hosted_reuses_standalone_checkpoint_and_stops_on_eof() {
    let dir = Scratch::new();
    let standalone = timeout(LIMIT, command(&dir.0).args(["demo", "--once"]).output())
        .await
        .unwrap()
        .unwrap();
    assert!(standalone.status.success());
    let expected: Value = serde_json::from_slice(&standalone.stdout).unwrap();
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(LIMIT)
        .build()
        .unwrap();
    for _ in 0..2 {
        let mut child = command(&dir.0)
            .args(["hosted", "demo", "--interval-ms", "3600000"])
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let line = timeout(LIMIT, lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let ready: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(ready["event"], "ready");
        assert_eq!(ready["protocol"], 1);
        assert_eq!(ready["capabilities"]["policy"], true);
        assert_eq!(ready["capabilities"]["maxBatchOrders"], 8);
        assert_eq!(ready["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(ready["pid"], child.id().unwrap());
        assert_eq!(ready["mode"], "simulation");
        assert_eq!(ready["auth"], false);
        assert_eq!(ready["ui"], false);
        assert_eq!(ready["api"], "/v1/");
        assert_eq!(ready["seq"], expected["seq"]);
        let origin = ready["origin"].as_str().unwrap();
        let port = origin
            .strip_prefix("http://127.0.0.1:")
            .unwrap()
            .parse::<u16>()
            .unwrap();
        assert_ne!(port, 0);
        let url = format!("{origin}/v1/snapshot");
        input.write_all(b"stop\n").await.unwrap();
        let frame: Value = client
            .get(&url)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(frame, expected);
        for path in [
            "/",
            "/embed",
            "/embed/",
            "/assets/app.js",
            "/assets/app.css",
        ] {
            assert_eq!(
                client
                    .get(format!("{origin}{path}"))
                    .send()
                    .await
                    .unwrap()
                    .status(),
                StatusCode::NOT_FOUND
            );
        }
        assert_eq!(
            client.post(&url).send().await.unwrap().status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
        assert_eq!(
            client
                .get(&url)
                .header("Origin", "https://foreign.invalid")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        let history: Value = client
            .get(format!("{origin}/v1/history?limit=1"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(history[0]["seq"], expected["seq"]);
        let mut event = client
            .get(format!("{origin}/v1/events"))
            .send()
            .await
            .unwrap();
        assert!(
            event.headers()["content-type"]
                .to_str()
                .unwrap()
                .starts_with("text/event-stream")
        );
        let mut bytes = Vec::new();
        while !bytes.ends_with(b"\n\n") && bytes.len() < 1024 {
            bytes.extend(event.chunk().await.unwrap().unwrap());
        }
        assert!(
            String::from_utf8(bytes)
                .unwrap()
                .contains(&format!(r#""seq":{}"#, expected["seq"]))
        );
        // A connected SSE client must not keep the child or its locks alive.
        drop(input);
        assert!(
            timeout(LIMIT, child.wait())
                .await
                .unwrap()
                .unwrap()
                .success()
        );
        assert!(lines.next_line().await.unwrap().is_none());
    }
}

#[tokio::test]
async fn hosted_rejects_one_shot_and_grant_commands_before_configuration_access() {
    let dir = Scratch::new();
    for args in [
        &["hosted", "demo", "--once"][..],
        &["hosted", "live", "approve", "missing.json"],
        &["hosted", "live", "preview", "missing.json"],
        &["hosted", "live", "restart", "missing.json", "--headless"],
    ] {
        let result = timeout(LIMIT, command(&dir.0).args(args).output())
            .await
            .unwrap()
            .unwrap();
        assert!(!result.status.success() && result.stdout.is_empty());
        assert!(String::from_utf8_lossy(&result.stderr).contains("hosted"));
    }
    assert_eq!(std::fs::read_dir(dir.0.as_path()).unwrap().count(), 0);
}
