//! Local grant ceremony. No secrets are accepted in the configuration.
use super::*;
use grid_engine::{
    authority::{Preview, Terms},
    ledger::{Limits, Lot},
};
use grid_store::AccountLock;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, BufRead, IsTerminal, Read},
    net::{Ipv4Addr, TcpListener},
    path::{Path, PathBuf},
};

#[derive(Deserialize, Serialize, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Strategy {
    #[default]
    #[serde(rename = "h2")]
    H2,
    #[serde(rename = "range-v3")]
    Range,
    #[serde(rename = "carry-v3")]
    Carry,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Config {
    #[serde(default)]
    pub strategy: Strategy,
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
    fn policy_path(path: &Path) -> PathBuf {
        let mut name = path.as_os_str().to_os_string();
        name.push(".policy.json");
        name.into()
    }

    pub fn request_policy(path: &Path, args: &[String]) -> Result<()> {
        use grid_engine::carry::Policy;
        use std::io::Write;
        let [bids, levels] = args else {
            return Err(
                "expected: live policy CONFIG anchored|flexible|ladder|continuous LEVELS".into(),
            );
        };
        let policy = Policy {
            bids: serde_json::from_value(json!(bids)).map_err(|_| "unknown Carry bid policy")?,
            levels: levels.parse().map_err(|_| "expected 1-4 levels")?,
        };
        policy.validate()?;
        if Self::read(path)?.strategy != Strategy::Carry {
            return Err("policy requires a Carry configuration".into());
        }
        let dest = Self::policy_path(path);
        let tmp = dest.with_extension(format!("{}.tmp", std::process::id()));
        let mut file = fs::File::create_new(&tmp)?;
        file.write_all(&serde_json::to_vec(&policy)?)?;
        file.sync_all()?;
        drop(file);
        fs::rename(tmp, dest)?;
        println!(
            "Carry policy requested. Check monitor.policy and resting orders after the next successful audit."
        );
        Ok(())
    }

    // Optional local data, never loaded as executable code. A missing file
    // keeps the committed policy, including on restart.
    pub fn policy(path: &Path) -> Result<Option<grid_engine::carry::Policy>> {
        let file = match fs::File::open(Self::policy_path(path)) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let mut bytes = Vec::new();
        file.take(1025).read_to_end(&mut bytes)?;
        if bytes.len() > 1024 {
            return Err("policy too large".into());
        }
        let policy: grid_engine::carry::Policy = serde_json::from_slice(&bytes)?;
        policy.validate()?;
        Ok(Some(policy))
    }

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
            match self.strategy {
                Strategy::H2 => grid_engine::authority::H_LIVE_VERSION,
                Strategy::Range => grid_engine::range::VERSION,
                Strategy::Carry => grid_engine::carry::VERSION,
            },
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
        if self.strategy == Strategy::Carry {
            println!(
                "HYPE Grid | {:?} HYPE/USDC spot | {} | Alo only\nAccount …{} | agent …{} | authorization {:x}\nCarry 7d / 6h, up to four orders per side | base {} HYPE | dip target {} USDC | bounds {}-{} | fee ceiling {}\nExisting V3 ledger required. Orders may sell below cost.",
                self.network,
                b.strategy_version(),
                &self.account[36..],
                &self.agent[36..],
                fingerprint,
                l.base,
                l.reserve,
                l.lower,
                l.upper,
                l.fee
            );
            return;
        }
        if self.strategy == Strategy::Range {
            println!(
                "HYPE Grid | {:?} HYPE/USDC spot | {} | Alo only\nAccount …{} | agent …{} | authorization {:x}\nUSDC opening {} / current {} | HYPE current {} / base {} / max {}\nRange 7d / 6h, 8 orders total x <= 0.20 HYPE | bounds {}-{} | fee ceiling {}\nNo H reserve, trend or cost floor. May sell below cost. Replace owned orders only after reconciliation.\nExpires UTC ms {} | cleanup {} ms | restart {} | active {} | unsettled {}",
                self.network,
                b.strategy_version(),
                &self.account[36..],
                &self.agent[36..],
                fingerprint,
                l.cash,
                ledger.cash(),
                ledger.hype(),
                l.base,
                l.maximum,
                l.lower,
                l.upper,
                l.fee,
                self.terms.expires_ms,
                self.terms.cleanup_ms,
                self.terms.allow_restart,
                ledger.active().count(),
                ledger.active().filter(|o| o.pending()).count()
            );
            return;
        }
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
    ) -> Result<grid_engine::authority::Authority> {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            return Err("local interactive approval required".into());
        }
        let preview = Preview::new(b.clone(), clock.bounds_ms()?.1)?;
        self.show(b, ledger);
        let phrase = match self.strategy {
            Strategy::H2 => format!("TRADE {:?} {}", self.network, &self.account[36..]),
            Strategy::Carry => format!("TRADE CARRY {:?} {}", self.network, &self.account[36..]),
            Strategy::Range => format!("TRADE V3 {:?} {}", self.network, &self.account[36..]),
        };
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
