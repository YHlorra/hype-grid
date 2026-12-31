//! One short-lived, explicitly configured agent signer. No credentials or exchange I/O here.
use grid_engine::{
    authority::Binding,
    execution::{Action, BatchPending, Pending},
    market::Network,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, Command},
    time::timeout,
};

const MAX_REPLY: usize = 256;

#[derive(Clone, Copy, Debug, thiserror::Error)]
#[error("signer unavailable, expired or rejected request")]
pub struct SignError;

#[derive(Clone)]
pub struct Signer {
    python: PathBuf,
    bridge: PathBuf,
    agent: String,
    account: String,
    spare: Arc<Mutex<Option<Spare>>>,
}

struct Spare {
    child: Child,
    started: std::time::Instant,
}

impl Spare {
    fn usable(&mut self) -> bool {
        self.started.elapsed() < Duration::from_secs(60)
            && matches!(self.child.try_wait(), Ok(None))
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Request<'a> {
    network: Network,
    account: &'a str,
    signer: &'a str,
    nonce: u64,
    expires_after: i64,
    grant_deadline: i64,
    action: &'a Action,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Signature {
    r: String,
    s: String,
    v: u8,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Envelope<'a> {
    action: &'a Action,
    nonce: u64,
    signature: Signature,
    expires_after: i64,
}

fn signing_budget(p: &BatchPending, now: i64) -> Result<Duration, SignError> {
    const SUBMIT_MS: i64 = 2_000;
    let nonce = i64::try_from(p.nonce).map_err(|_| SignError)?;
    let remaining = p.deadline.saturating_sub(now);
    if p.deadline > nonce.saturating_add(9_000) || remaining <= SUBMIT_MS {
        return Err(SignError);
    }
    Ok(Duration::from_millis(
        (remaining - SUBMIT_MS).min(5_000) as u64
    ))
}

fn signature(bytes: &[u8]) -> Result<Signature, SignError> {
    let line = bytes.strip_suffix(b"\n").ok_or(SignError)?;
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    // Serde structs also accept positional arrays. Only a single object is allowed here.
    if bytes.len() > MAX_REPLY
        || !line.starts_with(b"{")
        || line.contains(&b'\n')
        || line.contains(&b'\r')
    {
        return Err(SignError);
    }
    let sig: Signature = serde_json::from_slice(line).map_err(|_| SignError)?;
    if !matches!(sig.v, 27 | 28)
        || [&sig.r, &sig.s]
            .iter()
            .any(|s| !grid_engine::hex_id(s, 64) || s.bytes().any(|b| b.is_ascii_uppercase()))
    {
        return Err(SignError);
    }
    Ok(sig)
}

impl Signer {
    /// Both programs and their parent directories must be trusted. Preserve the venv's symlink.
    pub fn new(
        python: &Path,
        bridge: &Path,
        agent: &str,
        account: &str,
    ) -> Result<Self, SignError> {
        #[cfg(windows)]
        {
            use std::path::{Component, Prefix};
            for path in [python, bridge] {
                if !matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
                {
                    return Err(SignError);
                }
            }
            if !python
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
            {
                return Err(SignError);
            }
        }
        if !grid_engine::hex_id(account, 40)
            || !grid_engine::hex_id(agent, 40)
            || agent.eq_ignore_ascii_case(account)
            || !python.is_absolute()
            || !bridge.is_absolute()
            || python == bridge
            || bridge.extension().is_none_or(|ext| ext != "py")
            || !python.is_file()
            || !bridge.is_file()
        {
            return Err(SignError);
        }
        Ok(Self {
            python: python.to_owned(),
            bridge: bridge.to_owned(),
            agent: agent.to_ascii_lowercase(),
            account: account.to_ascii_lowercase(),
            spare: Arc::default(),
        })
    }

    fn request(&self, binding: &Binding, p: &BatchPending, now: i64) -> Result<Vec<u8>, SignError> {
        let terms = binding.terms();
        let nonce = i64::try_from(p.nonce).map_err(|_| SignError)?;
        let digest: [u8; 32] = Sha256::digest(self.account.as_bytes()).into();
        if binding.account_sha256() != digest
            || terms.cleanup_ms <= 0
            || terms.expires_ms <= terms.cleanup_ms
            || p.deadline >= terms.expires_ms
            || now < 0
            || nonce <= 0
            || nonce > now.saturating_add(1_000)
            || p.deadline <= now.max(nonce)
            || p.deadline > now.min(nonce).saturating_add(30_000)
            || p.ids.is_empty()
            || p.ids.len() > grid_engine::market::MAX_BATCH_ORDERS
            || p.ids.iter().any(|id| !grid_engine::hex_id(id, 32))
            || p.ids
                .iter()
                .map(|id| id.to_ascii_lowercase())
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                != p.ids.len()
        {
            return Err(SignError);
        }
        let network = binding.network();
        let asset = network.spot_asset();
        let valid = match &p.action {
            Action::Place(a) => {
                p.deadline < terms.expires_ms - terms.cleanup_ms && a.matches_ids(&p.ids, asset)
            }
            Action::Cancel(a) => a.matches_ids(&p.ids, &self.account, asset),
        };
        if !valid {
            return Err(SignError);
        }
        let mut line = serde_json::to_vec(&Request {
            network,
            account: &self.account,
            signer: &self.agent,
            nonce: p.nonce,
            expires_after: p.deadline,
            grant_deadline: terms.expires_ms,
            action: &p.action,
        })
        .map_err(|_| SignError)?;
        line.push(b'\n');
        if line.len() > 4096 {
            return Err(SignError);
        }
        Ok(line)
    }

    fn spawn(&self, preload: bool) -> Result<Child, SignError> {
        let mut cmd = Command::new(&self.python);
        cmd.args(["-I", "-B"])
            .arg(&self.bridge)
            .current_dir(self.bridge.parent().ok_or(SignError)?)
            .env_clear()
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        cmd.env(
            "SystemRoot",
            std::env::var_os("SystemRoot").ok_or(SignError)?,
        );
        #[cfg(target_os = "linux")]
        if let Ok(bus) = std::env::var("DBUS_SESSION_BUS_ADDRESS") {
            // Secret Service needs the local session bus. Never forward an arbitrary transport.
            if bus
                .strip_prefix("unix:path=/run/user/")
                .and_then(|s| s.strip_suffix("/bus"))
                .is_some_and(|uid| !uid.is_empty() && uid.bytes().all(|b| b.is_ascii_digit()))
            {
                cmd.env("DBUS_SESSION_BUS_ADDRESS", bus);
            }
        }
        if preload {
            cmd.env("HYPE_GRID_PRELOAD", "1");
        }
        cmd.spawn().map_err(|_| SignError)
    }

    /// At most one empty, one-shot interpreter. It receives neither a request
    /// nor wallet data during preload. It is never returned to the pool.
    pub fn prewarm(&self) {
        if let Ok(mut slot) = self.spare.lock() {
            if slot.as_mut().is_some_and(Spare::usable) {
                return;
            }
            *slot = None;
            if let Ok(child) = self.spawn(true) {
                *slot = Some(Spare {
                    child,
                    started: std::time::Instant::now(),
                });
            }
        }
    }

    pub fn discard_spare(&self) {
        if let Ok(mut slot) = self.spare.lock() {
            *slot = None;
        }
    }

    async fn invoke(&self, input: &[u8]) -> Result<Signature, SignError> {
        let spare = self.spare.lock().map_err(|_| SignError)?.take();
        let mut child = match spare {
            Some(mut spare) => {
                if spare.usable() {
                    spare.child
                } else {
                    self.spawn(false)?
                }
            }
            None => self.spawn(false)?,
        };
        let mut stdin = child.stdin.take().ok_or(SignError)?;
        stdin.write_all(input).await.map_err(|_| SignError)?;
        drop(stdin);
        let mut output = Vec::with_capacity(MAX_REPLY + 1);
        child
            .stdout
            .take()
            .ok_or(SignError)?
            .take((MAX_REPLY + 1) as u64)
            .read_to_end(&mut output)
            .await
            .map_err(|_| SignError)?;
        if output.len() > MAX_REPLY || !child.wait().await.map_err(|_| SignError)?.success() {
            return Err(SignError);
        }
        signature(&output)
    }

    /// Only after durable intent/nonce reservation and an independent authority check.
    /// Submit the result as-is to the client for the same account and network.
    pub async fn sign(&self, binding: &Binding, pending: &Pending) -> Result<Vec<u8>, SignError> {
        self.sign_batch(binding, &pending.to_batch()).await
    }

    pub async fn sign_batch(
        &self,
        binding: &Binding,
        pending: &BatchPending,
    ) -> Result<Vec<u8>, SignError> {
        let start = grid_engine::unix_ms().ok_or(SignError)?;
        let input = self.request(binding, pending, start)?;
        let budget = signing_budget(pending, start)?;
        let signature = timeout(budget, self.invoke(&input))
            .await
            .map_err(|_| SignError)??;
        let now = grid_engine::unix_ms().ok_or(SignError)?;
        signing_budget(pending, now)?;
        if now < start {
            return Err(SignError);
        }
        serde_json::to_vec(&Envelope {
            action: &pending.action,
            nonce: pending.nonce,
            signature,
            expires_after: pending.deadline,
        })
        .map_err(|_| SignError)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use grid_engine::{
        authority::Terms,
        market::{OrderIdentity, QuoteBounds, Side, mainnet_fixture},
    };
    use rust_decimal::dec;

    const ACCOUNT: &str = "0xAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const AGENT: &str = "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const ID: &str = "0x1234567890abcdef1234567890abcdef";
    const NOW: i64 = 1_700_000_000_000;

    fn signer() -> Signer {
        // Only the constructor and parser are exercised. No process is launched.
        let exe = std::env::current_exe().unwrap();
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../signer/bridge.py");
        assert!(Signer::new(&exe, &script, AGENT, AGENT).is_err());
        assert!(Signer::new(&exe, Path::new("bridge.py"), AGENT, ACCOUNT).is_err());
        Signer::new(&exe, &script, AGENT, ACCOUNT).unwrap()
    }

    fn binding(network: Network, account: &str) -> Binding {
        Binding::new(
            network,
            account,
            "test",
            b"offline",
            Terms {
                expires_ms: NOW + 20_000,
                cleanup_ms: 10_000,
                allow_restart: false,
            },
        )
        .unwrap()
    }

    fn pending(cancel: bool) -> BatchPending {
        let market = mainnet_fixture();
        let action = if cancel {
            let row = OrderIdentity {
                account: ACCOUNT,
                network: market.network,
                asset: market.asset,
                side: Side::Buy,
                cloid: ID,
                oid: 71,
            };
            Action::Cancel(market.cancel_owned(ACCOUNT, row, row).unwrap())
        } else {
            let bounds = QuoteBounds {
                min_price: dec!(34),
                max_price: dec!(37),
                best_bid: dec!(35),
                best_ask: dec!(36),
            };
            Action::Place(
                market
                    .alo_order(Side::Buy, dec!(35), dec!(0.3), ID, bounds)
                    .unwrap(),
            )
        };
        BatchPending {
            action,
            ids: vec![ID.to_owned()],
            nonce: NOW as u64,
            deadline: NOW + 5000,
        }
    }

    fn batch(cancel: bool) -> BatchPending {
        let mut p = pending(cancel);
        for i in 1..8 {
            let id = format!("0x{:032x}", i);
            let m = mainnet_fixture();
            if let Action::Cancel(action) = &mut p.action {
                let row = OrderIdentity {
                    account: ACCOUNT,
                    network: m.network,
                    asset: m.asset,
                    side: Side::Buy,
                    cloid: &id,
                    oid: 71 + i,
                };
                action
                    .append(m.cancel_owned(ACCOUNT, row, row).unwrap())
                    .unwrap();
            } else if let Action::Place(action) = &mut p.action {
                let buy = i % 2 == 1;
                let price = if buy {
                    dec!(35) - rust_decimal::Decimal::from(i)
                } else {
                    dec!(37) + rust_decimal::Decimal::from(i)
                };
                action
                    .append(
                        m.alo_order(
                            if buy { Side::Buy } else { Side::Sell },
                            price,
                            dec!(0.5),
                            &id,
                            QuoteBounds {
                                min_price: dec!(20),
                                max_price: dec!(50),
                                best_bid: dec!(35),
                                best_ask: dec!(36),
                            },
                        )
                        .unwrap(),
                    )
                    .unwrap();
            }
            p.ids.push(id);
        }
        p
    }

    #[test]
    fn whole_batch_is_ordered_bound_and_small_enough_for_bridge() {
        let signer = signer();
        let b = binding(Network::Mainnet, ACCOUNT);
        for cancel in [true, false] {
            let mut p = batch(cancel);
            let wire = signer.request(&b, &p, NOW).unwrap();
            assert!(wire.len() <= 4096);
            let request: serde_json::Value = serde_json::from_slice(&wire).unwrap();
            let name = if cancel { "cancels" } else { "orders" };
            assert_eq!(request["action"][name].as_array().unwrap().len(), 8);
            p.ids.swap(0, 7);
            assert!(signer.request(&b, &p, NOW).is_err());
            p.ids.swap(0, 7);
            p.ids[7] = p.ids[0].clone();
            assert!(signer.request(&b, &p, NOW).is_err());
            p.ids.pop();
            assert!(signer.request(&b, &p, NOW).is_err());
        }
        let mut p = pending(true);
        let m = mainnet_fixture();
        let row = OrderIdentity {
            account: AGENT,
            network: m.network,
            asset: m.asset,
            side: Side::Buy,
            cloid: ID,
            oid: 71,
        };
        p.action = Action::Cancel(m.cancel_owned(AGENT, row, row).unwrap());
        assert!(signer.request(&b, &p, NOW).is_err());
    }

    fn reply() -> String {
        format!(
            "{{\"r\":\"0x{}\",\"s\":\"0x{}\",\"v\":27}}\n",
            "1".repeat(64),
            "2".repeat(64)
        )
    }

    #[test]
    fn ordered_action_in_both_wire_frames() {
        let signer = signer();
        let binding = binding(Network::Mainnet, ACCOUNT);
        for (cancel, action) in [
            (
                false,
                r#"{"type":"order","orders":[{"a":10107,"b":true,"p":"35","s":"0.3","r":false,"t":{"limit":{"tif":"Alo"}},"c":"0x1234567890abcdef1234567890abcdef"}],"grouping":"na"}"#,
            ),
            (true, r#"{"type":"cancel","cancels":[{"a":10107,"o":71}]}"#),
        ] {
            let p = pending(cancel);
            let line = signer.request(&binding, &p, NOW).unwrap();
            let text = String::from_utf8(line).unwrap();
            assert!(text.ends_with(&format!("\"action\":{action}}}\n")));
            let frame: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(frame["account"], ACCOUNT.to_ascii_lowercase());
            assert_eq!(frame["signer"], AGENT);
            assert_eq!(frame["expiresAfter"], p.deadline);
            assert_eq!(frame["grantDeadline"], binding.terms().expires_ms);
            let out = serde_json::to_string(&Envelope {
                action: &p.action,
                nonce: p.nonce,
                signature: signature(reply().as_bytes()).unwrap(),
                expires_after: p.deadline,
            })
            .unwrap();
            assert!(out.starts_with(&format!("{{\"action\":{action},")));
            assert!(out.ends_with("\"expiresAfter\":1700000005000}"));
            assert!(!out.contains("grantDeadline"));
            assert!(
                !out.contains("vaultAddress")
                    && !out.contains("account")
                    && !out.contains("signer")
            );
        }
    }

    #[test]
    fn deny_mismatch_and_stale_before_spawn() {
        let signer = signer();
        let mut p = pending(false);
        let b = binding(Network::Mainnet, ACCOUNT);
        assert!(
            signer
                .request(&binding(Network::Mainnet, AGENT), &p, NOW)
                .is_err()
        );
        assert!(
            signer
                .request(&binding(Network::Testnet, ACCOUNT), &p, NOW)
                .is_err()
        );
        assert!(signer.request(&b, &p, p.deadline).is_err());
        assert!(signer.request(&b, &p, NOW - 1001).is_err());
        p.ids = vec![format!("0x{}", "d".repeat(32))];
        assert!(signer.request(&b, &p, NOW).is_err());
        p.ids = vec![ID.to_owned()];
        p.deadline = NOW + 10_000;
        assert!(signer.request(&b, &p, NOW).is_err());
        let mut cancel = pending(true);
        cancel.deadline = p.deadline;
        assert!(signer.request(&b, &cancel, NOW).is_ok());
        cancel.deadline = b.terms().expires_ms;
        assert!(signer.request(&b, &cancel, NOW).is_err());
        cancel.nonce = u64::MAX;
        assert!(signer.request(&b, &cancel, NOW).is_err());
    }

    #[test]
    fn signing_reserves_submission_time_without_extending_deadline() {
        let mut p = pending(false);
        assert_eq!(signing_budget(&p, NOW).unwrap(), Duration::from_secs(3));
        assert!(signing_budget(&p, p.deadline - 2_000).is_err());
        assert_eq!(
            signing_budget(&p, p.deadline - 2_001).unwrap(),
            Duration::from_millis(1)
        );
        p.deadline = NOW + 9_000;
        assert_eq!(signing_budget(&p, NOW).unwrap(), Duration::from_secs(5));
        p.deadline += 1;
        assert!(signing_budget(&p, NOW).is_err());
    }

    #[test]
    fn only_one_bounded_signature_object() {
        let good = reply();
        assert!(signature(good.replace("27}\n", "28}\r\n").as_bytes()).is_ok());
        for bad in [
            good.trim_end().to_owned(),
            format!("{good}{good}"),
            format!("{}\n", "x".repeat(257)),
            good.replace("27}", "26}"),
            good.replace("27}", "27,\"v\":27}"),
            good.replace("27}", "27,\"extra\":1}"),
            good.replace("0x1", "0xA"),
            good.replace(&"1".repeat(64), &"0".repeat(64)),
            good.replace("0x2", "0x"),
            good.replace(",\"s\"", ",\n\"s\""),
            format!("[\"0x{}\",\"0x{}\",27]\n", "1".repeat(64), "2".repeat(64)),
        ] {
            assert!(signature(bad.as_bytes()).is_err());
        }
    }
}
