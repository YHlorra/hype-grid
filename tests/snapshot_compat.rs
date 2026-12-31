#![cfg(feature = "app")]

use grid_view as view;
use hype_grid::{
    WARMUP,
    simulation::{Assumption, Simulation, synthetic},
};
use sha2::{Digest, Sha256};

// Released v0.3.2 and main produced this exact 192-line snapshot stream.
// Keep the release oracle independent of the implementation under test.
const RELEASED_SNAPSHOT_SHA256: &str =
    "a57685f1b25a4073c68c6e27420278da2a88c479a24478cf188fdf1681c07d14";

#[test]
fn released_normal_and_stress_snapshot_bytes_are_unchanged() {
    let mut digest = Sha256::new();
    let mut count = 0;
    for scenario in [Assumption::Normal, Assumption::Stress] {
        let mut sim = Simulation::demo(scenario);
        let mut frames = Vec::new();
        for i in 0..WARMUP + 96 {
            if let Some(changes) = sim.advance(synthetic(i as u64)).unwrap() {
                frames.push(
                    view::Frame::project(&sim, &changes, frames.len() as u64 + 1, "demo").unwrap(),
                );
                let value = view::snapshot(&frames, &[]).unwrap();
                // Match the released probe's println!("{}", value), including LF.
                digest.update(value.to_string().as_bytes());
                digest.update(b"\n");
                count += 1;
            }
        }
        assert_eq!(frames.len(), 96);
    }
    assert_eq!(count, 192);
    assert_eq!(format!("{:x}", digest.finalize()), RELEASED_SNAPSHOT_SHA256);
}
