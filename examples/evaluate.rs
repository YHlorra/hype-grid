//! Offline, independent UTC windows. Run from the project root with the local captures.
use hype_grid::{
    BAR_MS, WARMUP,
    candle::Candle,
    ledger::{MIN_ORDER, Phase, Token},
    market::Side,
    simulation::{Assumption, Simulation},
};
use rust_decimal::Decimal as D;
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, error::Error, fs};

const DAYS: [(&str, i64, &str); 3] = [
    (
        "2026-10-09",
        1_791_504_000_000,
        "dfe1efc9175b0d62144b06bdb0d7eeb8da4eec61a4e87afa2f65aad208baddad",
    ),
    (
        "2026-10-29",
        1_793_232_000_000,
        "fe76925b162fdc38f8c259683602bcc8c0e0145b206c6ce731cfe1f598205e83",
    ),
    (
        "2026-11-14",
        1_794_614_400_000,
        "057f68d1e11afa64e6a184df25e1ade68546e47d59cd62f54f6b8cca6888aaa5",
    ),
];

#[derive(Default)]
struct Drawdown {
    peak: D,
    worst_pct: D,
}

impl Drawdown {
    fn mark(&mut self, value: D) {
        self.peak = self.peak.max(value);
        self.worst_pct = self
            .worst_pct
            .max((self.peak - value) * D::ONE_HUNDRED / self.peak);
    }
}

fn evaluate(bars: &[Candle], scenario: Assumption) -> Result<(), Box<dyn Error>> {
    let mut sim = Simulation::demo(scenario);
    let opening = &sim.paper.ledger;
    let (cash, hype) = (opening.cash(), opening.hype());
    let (base, rate) = (opening.limits().base, opening.limits().fee);
    let first = bars[WARMUP].open;
    let mut full = Drawdown::default();
    let mut trading = Drawdown::default();
    full.mark(cash + hype * first);
    trading.mark(cash + (hype - base) * first);
    let (mut low, mut tight, mut no_bid) = (0, 0, 0);
    let (mut fills, mut restarts, mut compared) = (0, 0, 0);
    let mut resumed: Option<Simulation> = None;
    println!(
        "{scenario:?} start HYPE={hype} USDC={cash} base={base} fee={rate} equity={}",
        cash + hype * first
    );
    for (i, bar) in bars.iter().enumerate() {
        if i < WARMUP {
            assert!(sim.advance(bar.clone())?.is_none());
            continue;
        }
        let n = i + 1 - WARMUP;
        // The state entering a bar lasts until its closing match and decision.
        let before = &sim.paper.ledger;
        let free = before.available(&before.simulated_account())?.cash;
        low += i64::from(before.cash() < MIN_ORDER) * BAR_MS;
        tight += i64::from(free < MIN_ORDER * (D::ONE + rate)) * BAR_MS;
        let bid = before
            .active()
            .any(|o| o.side == Side::Buy && o.phase == Phase::Open && o.remaining() > D::ZERO);
        no_bid += i64::from(!bid) * BAR_MS;

        let changes = sim
            .advance(bar.clone())
            .map_err(|e| format!("{scenario:?} #{n} {}: {e}", bar.start))?
            .expect("decision after warmup");
        fills += changes.fills;
        let ledger = &sim.paper.ledger;
        assert_eq!(ledger.last_close(), bar.close_ms());
        assert!(sim.model.history().iter().eq(&bars[i - WARMUP..=i]));
        full.mark(ledger.cash() + ledger.hype() * bar.close);
        trading.mark(ledger.cash() + (ledger.hype() - base) * bar.close);
        if let Some(other) = &mut resumed {
            assert_eq!(other.advance(bar.clone())?, Some(changes), "#{n}");
            assert_eq!(other.model, sim.model, "#{n}");
            assert_eq!(other.paper, sim.paper, "#{n}");
            compared += 1;
        }
        if n == 24 || n == 48 {
            let bytes = sim.save()?;
            let mut other = Simulation::restore(&bytes)?;
            assert_eq!(other.model, sim.model);
            assert_eq!(other.paper, sim.paper);
            assert!(other.advance(bar.clone())?.is_none());
            assert_eq!(other.save()?, bytes);
            resumed = Some(other);
            restarts += 1;
        }
    }
    assert_eq!((restarts, compared), (2, 24));
    let ledger = &sim.paper.ledger;
    assert_eq!(ledger.fills().count(), fills as usize);
    let (mut coins, mut dollars) = (hype, cash);
    let (mut hype_fee, mut cash_fee) = (D::ZERO, D::ZERO);
    for f in ledger.fills() {
        match (f.side, f.token) {
            (Side::Buy, Token::HYPE) => {
                hype_fee += f.fee;
                coins += f.qty - f.fee;
                dollars -= f.qty * f.price;
            }
            (Side::Sell, Token::USDC) => {
                cash_fee += f.fee;
                coins -= f.qty;
                dollars += f.qty * f.price - f.fee;
            }
            _ => panic!("unexpected simulation fee token"),
        }
    }
    assert_eq!((coins, dollars), (ledger.hype(), ledger.cash()));
    let last = bars.last().unwrap().close;
    let equity = dollars + coins * last;
    let hold = cash + hype * last;
    let excess = equity - hold;
    assert_eq!(excess, ledger.excess(last));
    println!(
        "  fills={fills} HYPE={coins} USDC={dollars} fees_HYPE={hype_fee} fees_USDC={cash_fee}"
    );
    println!(
        "  equity={equity} hold={hold} excess={excess} excess_HYPE={:.8}",
        (excess / last).round_dp(8)
    );
    println!(
        "  drawdown_pct={:.6} ex_base_pct={:.6} low_min={} tight_min={} no_bid_min={} restarts={restarts} compared={compared}",
        full.worst_pct.round_dp(6),
        trading.worst_pct.round_dp(6),
        low / 60000,
        tight / 60000,
        no_bid / 60000
    );
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut timestamps = BTreeSet::new();
    for (day, start, expected) in DAYS {
        let bytes = fs::read(format!(".research-cache/{day}.json"))?;
        let hash = format!("{:x}", Sha256::digest(&bytes));
        assert_eq!(hash, expected, "{day}");
        let bars: Vec<Candle> = serde_json::from_slice(&bytes)?;
        assert_eq!(bars.len(), WARMUP + 48);
        for (i, bar) in bars.iter().enumerate() {
            assert_eq!(bar.start, start + (i as i64 - WARMUP as i64) * BAR_MS);
            assert!(timestamps.insert(bar.start));
            bar.validate("@107", bar.start + BAR_MS)?;
        }
        let open = bars[WARMUP].open;
        let close = bars.last().unwrap().close;
        println!(
            "{day} sha256={hash} open={open} close={close} change_pct={:.4}",
            ((close / open - D::ONE) * D::ONE_HUNDRED).round_dp(4)
        );
        for scenario in [Assumption::Normal, Assumption::Stress] {
            evaluate(&bars, scenario)?;
        }
    }
    assert_eq!(timestamps.len(), 2196);
    println!(
        "unique_bars={} decisions_per_scenario=144 restarts_per_scenario=6 followups_per_scenario=72",
        timestamps.len()
    );
    Ok(())
}
