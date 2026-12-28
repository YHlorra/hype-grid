//! Local grant ceremony. No secrets are accepted in the configuration.
use super::*;
use hype_grid::{
    authority::{Preview, Terms},
    ledger::{Limits, Lot},
    store::AccountLock,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, BufRead, IsTerminal, Read},
    net::{Ipv4Addr, TcpListener},
    path::{Path, PathBuf},
};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Config {
    pub network: Network,
    pub account: String,
    pub agent: String,
    pub python: PathBuf,
    pub bridge: PathBuf,
    pub limits: Limits,
    pub lots: Vec<Lot>,
    pub terms: Terms,
}
impl Config {
    pub fn read(path: &Path) -> Result<Self> {
        let mut bytes = vec![];
        fs::File::open(path)?.take(65537).read_to_end(&mut bytes)?;
        if bytes.len() > 65536 {
            return Err("configuration too large".into());
        }
        let mut cfg: Self = serde_json::from_slice(&bytes)
            .map_err(|_| "invalid configuration fields or decimal amounts")?;
        cfg.account.make_ascii_lowercase();
        cfg.agent.make_ascii_lowercase();
        cfg.binding()?;
        Ok(cfg)
    }
    // The immutable identity excludes the term only, so renewal cannot reset inventory.
    pub fn binding(&self) -> Result<Binding> {
        let t = self.terms;
        if self.account == self.agent
            || t.cleanup_ms < 60_000
            || self.limits.fee < rust_decimal::dec!(0.0004)
            || !self.python.is_absolute()
            || !self.bridge.is_absolute()
            || self
                .lots
                .iter()
                .any(|l| l.source.starts_with("fill:") || l.source.len() > 128)
        {
            return Err(
                "require distinct agent, absolute signer paths, verified lots, fee >=0.0004 and cleanup >=60s"
                    .into(),
            );
        }
        self.limits.validate()?;
        Binding::new(self.network, &self.agent, "agent", b"id", t)?;
        let encoded = serde_json::to_vec(&(
            &self.agent,
            &self.python,
            &self.bridge,
            &self.limits,
            &self.lots,
            "HYPE/USDC:Alo",
        ))?;
        Ok(Binding::new(
            self.network,
            &self.account,
            "H/2-live/1",
            &encoded,
            t,
        )?)
    }
    pub fn scope(&self) -> String {
        format!(
            "{:x}",
            Sha256::digest(format!("{:?}/{}", self.network, self.account))
        )
    }
    pub fn opening(&self, now: i64) -> Result<Ledger> {
        if self.lots.iter().any(|l| l.time > now) {
            return Err("future opening inventory".into());
        }
        Ok(Ledger::new_live(
            format!("{}:{now}", self.scope()),
            self.limits.clone(),
            self.lots.clone(),
        )?)
    }
    pub fn show(&self, b: &Binding, ledger: &Ledger) {
        let l = &self.limits;
        let fingerprint = Sha256::digest(serde_json::to_vec(b).expect("binding"));
        println!(
            "HYPE Grid | {:?} HYPE/USDC spot | H/2 | Alo only | 4 bids + 4 asks\nAccount …{} | agent …{} | authorization {:x}\nUSDC opening {} / current {} / dip reserve {} | HYPE current {} / base {} / max {}\nBounds {}–{} USDC | fee ceiling {} | minimum gain {}\nExpires UTC ms {} | cleanup {} ms | restart {} | active {} | unsettled {}",
            self.network,
            &self.account[36..],
            &self.agent[36..],
            fingerprint,
            l.cash,
            ledger.cash(),
            l.reserve,
            ledger.hype(),
            l.base,
            l.maximum,
            l.lower,
            l.upper,
            l.fee,
            l.profit,
            self.terms.expires_ms,
            self.terms.cleanup_ms,
            self.terms.allow_restart,
            ledger.active().count(),
            ledger.active().filter(|o| o.pending()).count()
        );
    }
    pub fn approve(
        &self,
        b: &Binding,
        clock: &Clock,
        ledger: &Ledger,
        path: &Path,
    ) -> Result<hype_grid::authority::Authority> {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            return Err("local interactive approval required".into());
        }
        let preview = Preview::new(b.clone(), clock.bounds_ms()?.1)?;
        self.show(b, ledger);
        let phrase = format!("TRADE {:?} {}", self.network, &self.account[36..]);
        println!(
            "Live orders can lose funds. Confirm locally before {} UTC ms by typing {phrase}",
            preview.valid_until_ms()
        );
        let mut answer = String::new();
        io::stdin().lock().take(100).read_line(&mut answer)?;
        let now = clock.bounds_ms()?.1;
        if answer.trim() != phrase || now >= self.terms.expires_ms - self.terms.cleanup_ms {
            return Err("approval declined or cleanup has started".into());
        }
        Ok(preview.approve(&Config::read(path)?.binding()?, now)?)
    }
}

// File locks protect durable state. Machine-local bind locks additionally exclude
// a copy of this executable in another directory. Hash collisions deny a start.
pub(super) struct Ownership {
    _files: [AccountLock; 2],
    _guards: Vec<TcpListener>,
}
impl Ownership {
    pub fn acquire(root: &Path, cfg: &Config) -> Result<Self> {
        let network = format!("{:?}", cfg.network);
        let mut ports = std::collections::BTreeSet::new();
        for id in [&cfg.account, &cfg.agent] {
            let digest = Sha256::digest(format!("{network}/{id}"));
            ports.insert(20000 + u16::from_be_bytes([digest[0], digest[1]]) % 20000);
        }
        let guards = ports
            .into_iter()
            .map(|p| TcpListener::bind((Ipv4Addr::LOCALHOST, p)))
            .collect::<io::Result<Vec<_>>>()
            .map_err(|_| "account or agent already in use, or machine lock unavailable")?;
        let files = [
            AccountLock::acquire(root, &network, &cfg.account)?,
            AccountLock::acquire(root, &network, &cfg.agent)?,
        ];
        Ok(Self {
            _files: files,
            _guards: guards,
        })
    }
}
