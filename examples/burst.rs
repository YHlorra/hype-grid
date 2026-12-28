//! Wall-paced synthetic BBO load. No sockets, signer, or order dispatch.
#[cfg(not(feature = "app"))]
fn main() {
    eprintln!("burst requires the app feature");
}

#[cfg(feature = "app")]
#[tokio::main(worker_threads = 2)]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    use burst::measure;
    use std::{fs, path::Path, time::Duration};

    struct Scratch(std::path::PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            if let Err(error) = fs::remove_dir_all(&self.0) {
                eprintln!("cleanup {}: {error}", self.0.display());
            }
        }
    }
    let mut salt = [0; 8];
    getrandom::fill(&mut salt).expect("directory suffix");
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("target/burst-{:016x}", u64::from_le_bytes(salt)));
    fs::create_dir(&root)?;
    let scratch = Scratch(root.clone());
    let result = tokio::time::timeout(Duration::from_secs(80), async {
        for (name, speed, stall) in [
            ("normal", 1, false),
            ("fast", 10, false),
            ("overflow", 10, true),
        ] {
            let row = measure(&root.join(name), speed, stall).await?;
            println!("{name} {row}");
        }
        Ok::<_, Box<dyn std::error::Error>>(())
    })
    .await;
    drop(scratch);
    assert!(!root.try_exists()?);
    result?
}

#[cfg(feature = "app")]
mod burst {
    use hype_grid::{
        BAR_MS, WARMUP,
        authority::{Binding, Preview, Terms},
        crash::Trigger,
        execution::Session,
        feed::Tick,
        market::{Network, Side},
        planner::Book,
        simulation::{Assumption, Simulation, synthetic},
        store::Store,
        venue::Book as Quote,
    };
    use rust_decimal::dec;
    use serde_json::{Value, json};
    use std::{error::Error, path::Path, time::Duration};
    use tokio::{
        sync::{mpsc, oneshot},
        time::{Instant, sleep_until},
    };

    const CAPACITY: usize = 32;

    // Alternate the two observed gaps in docs/feed.md. Scale absolute deadlines to avoid drift.
    fn offset(i: usize, speed: usize) -> Duration {
        Duration::from_micros(((i / 2 * 587_000 + i % 2 * 186_000) / speed) as u64)
    }

    fn stats(mut times: Vec<u128>) -> Value {
        times.sort_unstable();
        let n = times.len();
        json!([
            times[(n * 50).div_ceil(100) - 1],
            times[(n * 99).div_ceil(100) - 1],
            times[n - 1]
        ])
    }

    pub async fn measure(path: &Path, speed: usize, stall: bool) -> Result<Value, Box<dyn Error>> {
        let mut sim = Simulation::demo(Assumption::Normal);
        for i in 0..=WARMUP {
            sim.advance(synthetic(i as u64))?;
        }
        let t = sim.paper.ledger.last_close();
        let mid = synthetic(WARMUP as u64 - 1).close;
        let binding = Binding::new(
            Network::Mainnet,
            "0x2222222222222222222222222222222222222222",
            "offline-burst",
            b"synthetic",
            Terms {
                expires_ms: t + BAR_MS,
                cleanup_ms: 120_000,
                allow_restart: false,
            },
        )?;
        // Session needs an Authority. A revoked synthetic fixture cannot dispatch.
        let mut auth = Preview::new(binding.clone(), t)?.approve(&binding, t)?;
        auth.revoke();
        let mut run = Session::new(auth, sim.paper.ledger, t);
        run.history = sim.model.history().iter().cloned().collect();
        run.checkpoint = String::from_utf8(sim.model.checkpoint()?)?;
        assert_eq!(run.ledger.active().count(), 8);
        let mut store = Store::open(path, "burst")?;
        let (tx, mut rx) = mpsc::channel(CAPACITY);
        let (release, blocked) = oneshot::channel();
        let intervals = 100 * speed;
        let frames = if stall { CAPACITY + 1 } else { intervals + 1 };
        let producer = tokio::spawn(async move {
            let mut sent = Vec::with_capacity(frames);
            let mut peak = 0;
            let mut rejected = 0;
            let mut jitter = Vec::with_capacity(frames);
            let start = Instant::now();
            for i in 0..frames {
                let elapsed = offset(i, speed);
                let due = start + elapsed;
                let base = match 4 * i / intervals {
                    1 => (mid * dec!(0.94)).round_dp(3),
                    2 => dec!(50),
                    _ => mid,
                };
                let px = if i % 2 == 0 { base } else { base + dec!(0.001) };
                let tick = Tick::Book(Quote {
                    bid: px - dec!(0.001),
                    ask: px + dec!(0.001),
                    time: t + elapsed.as_millis() as i64,
                });
                if i > 0 {
                    sleep_until(due).await;
                }
                let now = Instant::now();
                match tx.try_send(tick) {
                    Ok(()) => {
                        peak = peak.max(CAPACITY - tx.capacity());
                        sent.push(now);
                        jitter.push((now - due).as_nanos());
                    }
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        rejected += 1;
                        let _ = release.send(());
                        tx.send(Tick::Offline).await.unwrap();
                        break;
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => panic!("consumer closed"),
                }
            }
            (sent, jitter, peak, rejected)
        });
        if stall {
            blocked.await?;
        }
        let mut observed = Vec::with_capacity(frames);
        let mut changes = Vec::new();
        let mut offline = 0;
        let mut seq = 0;
        let mut last = t;
        while let Some(tick) = rx.recv().await {
            let arrived = Instant::now();
            let kind = match tick {
                Tick::Book(b) => {
                    assert_eq!(offline, 0);
                    assert_eq!(b.time, t + offset(observed.len(), speed).as_millis() as i64);
                    last = b.time;
                    let before = run.circuit.active;
                    run.mark(
                        &sim.model,
                        Book {
                            bid: b.bid,
                            ask: b.ask,
                            at: last,
                        },
                        false,
                    )?;
                    if before != run.circuit.active {
                        run.queue_risk(false);
                        changes.push((
                            observed.len(),
                            last,
                            run.circuit.active,
                            run.withdrawals.len(),
                        ));
                        Some("risk")
                    } else {
                        None
                    }
                }
                Tick::Offline => {
                    offline += 1;
                    run.authority.reconnect();
                    run.queue_risk(true);
                    Some("offline")
                }
                Tick::Sync(..) => unreachable!(),
            };
            if let Some(kind) = kind {
                seq = store.commit(
                    seq,
                    last,
                    kind,
                    &serde_json::to_vec(&run)?,
                    &serde_json::to_vec(&run.withdrawals)?,
                )?;
            }
            if offline == 0 {
                observed.push((arrived, Instant::now()));
            }
        }
        let (sent, jitter, peak, rejected) = producer.await?;
        let n = observed.len();
        assert_eq!(sent.len(), n);
        let span = (observed[n - 1].1 - sent[0]).as_secs_f64();
        let lag = observed
            .iter()
            .zip(&sent)
            .map(|(o, s)| (o.0 - *s).as_nanos())
            .collect();
        let finish = observed
            .iter()
            .zip(&sent)
            .map(|(o, s)| (o.1 - *s).as_nanos())
            .collect();
        let report = json!({"speed":speed,"first_ms":t,"last_ms":last,"span_ms":last-t,
            "wall_s":span,"updates_s":(n-1) as f64/span,"planned":frames,"accepted":sent.len(),
            "processed":n,"dropped":rejected,"offline":offline,"capacity":CAPACITY,"sampled_peak":peak,
            "scheduled_late_ns":stats(jitter),"receive_lag_ns":stats(lag),"finish_lag_ns":stats(finish),
            "transitions":changes,"withdrawals":run.withdrawals.len(),"commits":seq});
        drop(store);
        let record = Store::open(path, "burst")?
            .latest()?
            .ok_or("missing record")?;
        let restored: Session = serde_json::from_slice(&record.state)?;
        assert_eq!(restored.withdrawals, run.withdrawals);
        assert_eq!(record.seq, seq);
        assert_eq!(n + offline, frames, "{report}");
        if stall {
            assert_eq!(
                (peak, n, offline, run.withdrawals.len()),
                (CAPACITY, CAPACITY, 1, 8)
            );
        } else {
            assert_eq!(offline, 0, "{report}");
            assert_eq!(
                changes.iter().map(|c| (c.0, c.2, c.3)).collect::<Vec<_>>(),
                [
                    (intervals / 4, Some(Trigger::CrashProtect), 4),
                    (intervals / 2, Some(Trigger::ExtremeDip), 4)
                ]
            );
            assert!(restored.ledger.halted() && run.ledger.halted());
            assert!(
                run.withdrawals
                    .iter()
                    .all(|id| run.ledger.order(id).unwrap().side == Side::Buy)
            );
        }
        Ok(report)
    }
}
