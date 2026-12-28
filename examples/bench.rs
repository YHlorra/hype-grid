//! Offline component timings. tools/bench.py supplies an isolated working directory.
use hype_grid::{
    WARMUP,
    simulation::{Assumption, Simulation, synthetic},
};
use serde_json::{Value, json};
use std::{error::Error, time::Instant};

#[cfg(feature = "app")]
#[path = "../src/view.rs"]
mod view;

#[cfg(feature = "app")]
fn risk(seed: Simulation) -> Result<Value, Box<dyn Error>> {
    use hype_grid::{
        ledger::Phase,
        market::Side,
        planner::{Book, should_cancel},
        simulation::Changes,
        store::Store,
    };
    use rust_decimal::dec;
    use std::{env, fs, path::Path};

    let dir = env::current_dir()?.canonicalize()?;
    let target = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .canonicalize()?;
    if dir.parent() != Some(&target)
        || !dir
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("bench-")
    {
        return Err("run via tools/bench.py".into());
    }
    fs::create_dir("risk")?;
    let path = Path::new("risk/intent.sqlite");
    let mut store = Store::open(path, "bench")?;
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let mut times = Vec::new();
    let mut size = 0;
    for i in 0..512 {
        let mut sim = seed.clone();
        let at = sim.paper.ledger.last_close() + i as i64 + 1;
        let book = Book {
            bid: dec!(49.999),
            ask: dec!(50.001),
            at,
        };
        let start = Instant::now();
        let reference = sim.model.crash_reference()?;
        let verdict = sim.paper.circuit.book(&reference, book.mid()?, at, true)?;
        assert!(verdict.trigger.is_some());
        let ledger = &mut sim.paper.ledger;
        ledger.set_crash(sim.paper.circuit.active.is_some());
        let batch: Vec<_> = ledger
            .active()
            .filter(|o| should_cancel(o, ledger.direction(), ledger.halted(), false))
            .map(|o| (o.id.clone(), o.oid.unwrap()))
            .collect();
        assert_eq!(batch.len(), 4);
        for (id, oid) in &batch {
            ledger.cancel(id, *oid)?;
        }
        let planned = Instant::now();
        let frame = view::Frame::project(&sim, &Changes::default(), i + 1, "demo")?;
        let state = sim.save()?;
        let snapshot = serde_json::to_vec(&frame)?;
        let encoded = Instant::now();
        let seq = store.commit(i, at, "cancel", &state, &snapshot)?;
        let committed = Instant::now();
        // Benchmark-only sink. No exchange sender is registered or invoked.
        tx.try_send((seq, batch))?;
        let queued = Instant::now();
        times.push([
            (planned - start).as_nanos(),
            (encoded - planned).as_nanos(),
            (committed - encoded).as_nanos(),
            (queued - committed).as_nanos(),
            (queued - start).as_nanos(),
        ]);
        let (received, requests) = rx.try_recv()?;
        assert_eq!(received, i + 1);
        for (id, oid) in requests {
            let order = sim.paper.ledger.order(&id).unwrap();
            assert_eq!(
                (order.side, order.phase, order.oid),
                (Side::Buy, Phase::Cancelling, Some(oid))
            );
        }
        size = state.len() + snapshot.len();
    }
    drop(store);
    let last = Store::open(path, "bench")?.latest()?.unwrap();
    assert_eq!(last.seq, times.len() as u64);
    let restored = Simulation::restore(&last.state)?;
    assert_eq!(
        restored
            .paper
            .ledger
            .active()
            .filter(|o| o.phase == Phase::Cancelling)
            .count(),
        4
    );
    let frame = serde_json::from_slice(&last.snapshot)?;
    assert_eq!(view::snapshot(&[frame], &[]).unwrap()["seq"], last.seq);
    Ok(
        json!({"seed_close":seed.paper.ledger.last_close(), "last_bytes":size,
        "fields":["risk", "encode", "commit", "test_queue", "total"], "ns":times}),
    )
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut sim = Simulation::demo(Assumption::Normal);
    for i in 0..WARMUP {
        assert!(sim.advance(synthetic(i as u64))?.is_none());
    }
    let mut model = sim.model.clone();
    let mut push = Vec::new();
    let mut advance = Vec::new();
    let mut seed = None;
    for i in WARMUP..WARMUP + 4096 {
        let bar = synthetic(i as u64);
        let at = bar.close_ms();
        let input = bar.clone();
        let start = Instant::now();
        let signal = model.push(input, at)?;
        push.push(start.elapsed().as_nanos());
        assert_eq!(signal.unwrap().close_ms, at);
        if advance.len() < 512 {
            let start = Instant::now();
            let changes = sim.advance(bar)?;
            advance.push(start.elapsed().as_nanos());
            assert!(changes.is_some());
            let ledger = &sim.paper.ledger;
            if seed.is_none()
                && ledger.active().count() == 8
                && !ledger.halted()
                && ledger.direction() == 0
            {
                seed = Some(sim.clone());
            }
        }
    }
    #[cfg(feature = "app")]
    let protection = risk(seed.ok_or("no eight-order fixture")?)?;
    #[cfg(not(feature = "app"))]
    let protection = Value::Null;
    println!(
        "{}",
        json!({"push_ns":push, "advance_ns":advance, "protection":protection})
    );
    Ok(())
}
