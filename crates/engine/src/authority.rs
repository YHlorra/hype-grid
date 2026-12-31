//! Offline permission checks. Keep state in trusted local storage, under the account
//! writer lock. Persist changes (including denials) before acting on them. Readiness
//! is process-local. A restored grant always requires fresh reconciliation.
use crate::{BAR_MS, market::Network};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Identity bound to historical H live grants.
pub const H_LIVE_VERSION: &str = "H/2-live/1";

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AuthorityError {
    #[error("invalid account, strategy, configuration or grant terms")]
    InvalidBinding,
    #[error("preview no longer valid or approved inputs changed")]
    InvalidPreview,
    #[error("invalid or regressing timestamp")]
    Clock,
    #[error("nonce outside the permitted time window")]
    Nonce,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Terms {
    /// Earlier of the local deadline and the agent's deadline, UTC milliseconds.
    pub expires_ms: i64,
    pub cleanup_ms: i64,
    pub allow_restart: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    network: Network,
    account_sha256: [u8; 32],
    strategy_version: String,
    config_sha256: [u8; 32],
    terms: Terms,
}

impl Binding {
    pub fn strategy_version(&self) -> &str {
        &self.strategy_version
    }
    pub fn network(&self) -> Network {
        self.network
    }
    pub fn terms(&self) -> Terms {
        self.terms
    }
    pub fn account_sha256(&self) -> [u8; 32] {
        self.account_sha256
    }
    pub fn config_sha256(&self) -> [u8; 32] {
        self.config_sha256
    }
    /// Supply the actual trading address and canonical, non-secret configuration
    /// bytes covering signer identity, market, budgets, lots and all risk limits.
    pub fn new(
        network: Network,
        account: &str,
        strategy_version: &str,
        config: &[u8],
        terms: Terms,
    ) -> Result<Self, AuthorityError> {
        if !crate::hex_id(account, 40)
            || strategy_version.trim().is_empty()
            || config.is_empty()
            || terms.cleanup_ms <= 0
            || terms.expires_ms <= terms.cleanup_ms
        {
            return Err(AuthorityError::InvalidBinding);
        }
        Ok(Self {
            network,
            account_sha256: Sha256::digest(account.to_ascii_lowercase()).into(),
            strategy_version: strategy_version.to_owned(),
            config_sha256: Sha256::digest(config).into(),
            terms,
        })
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preview {
    binding: Binding,
    created_ms: i64,
}

impl Preview {
    pub fn new(binding: Binding, now_ms: i64) -> Result<Self, AuthorityError> {
        if now_ms < 0 || now_ms >= binding.terms.expires_ms {
            return Err(AuthorityError::InvalidPreview);
        }
        Ok(Self {
            binding,
            created_ms: now_ms,
        })
    }

    pub fn valid_until_ms(&self) -> i64 {
        let until_close = BAR_MS - self.created_ms.rem_euclid(BAR_MS);
        self.created_ms
            .saturating_add(600_000.min(until_close))
            .min(self.binding.terms.expires_ms)
    }

    /// Only call for an explicit local approval. Rebuild `current` from live inputs.
    pub fn approve(self, current: &Binding, now_ms: i64) -> Result<Authority, AuthorityError> {
        if &self.binding != current
            || self.created_ms < 0
            || now_ms < self.created_ms
            || now_ms >= self.valid_until_ms()
        {
            return Err(AuthorityError::InvalidPreview);
        }
        Ok(Authority {
            binding: self.binding,
            intent: Intent::Running,
            last_ms: now_ms,
            revoked: false,
            session: Session::Reconciling,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Intent {
    Running,
    Paused,
    Stopped,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Session {
    #[default]
    Restarted,
    Reconciling,
    Ready,
}

/// Recompute for every dispatch. Unknown outcomes keep their reservations.
#[derive(Clone, Copy, Debug, Default)]
pub struct Checks {
    pub exclusive: bool,
    pub market_fresh: bool,
    pub outcomes_known: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Block {
    Revoked,
    Expired,
    ClockRollback,
    BindingChanged,
    RestartDenied,
    MissingLock,
    Cleanup,
    Paused,
    Stopped,
    Unreconciled,
    UnknownOutcome,
    StaleMarket,
}

/// Cancellation always requires separate proof from `Market::cancel_owned`.
/// Trading still requires the strategy, price, inventory and risk checks.
#[must_use]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    ReadOnly(Block),
    CancelOnly(Block),
    Trading,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Authority {
    binding: Binding,
    intent: Intent,
    last_ms: i64,
    revoked: bool,
    #[serde(skip)]
    session: Session,
}

impl Authority {
    pub fn binding(&self) -> &Binding {
        &self.binding
    }
    /// A configured H -> V3 upgrade carries an existing restart grant forward.
    /// It cannot issue, renew or un-revoke an account grant.
    pub fn adopt_range(&mut self, target: &Binding, now: i64) -> Result<(), AuthorityError> {
        self.transition(target, now, H_LIVE_VERSION, crate::range::VERSION)
    }
    pub(crate) fn adopt_carry(&mut self, target: &Binding, now: i64) -> Result<(), AuthorityError> {
        self.transition(target, now, crate::range::VERSION, crate::carry::VERSION)
    }
    fn transition(
        &mut self,
        target: &Binding,
        now: i64,
        from: &str,
        to: &str,
    ) -> Result<(), AuthorityError> {
        let mut expected = self.binding.clone();
        expected.strategy_version = to.into();
        if self.binding.strategy_version != from
            || &expected != target
            || self.revoked
            || self.intent != Intent::Running
            || !self.binding.terms.allow_restart
            || now < self.last_ms
            || now >= self.binding.terms.expires_ms - self.binding.terms.cleanup_ms
        {
            return Err(AuthorityError::InvalidBinding);
        }
        self.binding = expected;
        self.last_ms = now;
        self.restart();
        Ok(())
    }

    pub fn intent(&self) -> Intent {
        self.intent
    }

    pub fn pause(&mut self) {
        if self.intent == Intent::Running {
            self.intent = Intent::Paused;
        }
    }

    /// Local control only. Stopping closes this run permanently.
    pub fn resume(&mut self) {
        if self.intent == Intent::Paused {
            self.intent = Intent::Running;
            self.reconnect();
        }
    }

    pub fn stop(&mut self) {
        self.intent = Intent::Stopped;
    }

    pub fn revoke(&mut self) {
        self.revoked = true;
    }

    /// Invalidate ledger readiness on disconnect, a history gap or lost lock.
    pub fn reconnect(&mut self) {
        if self.session == Session::Ready {
            self.session = Session::Reconciling;
        }
    }

    pub fn restart(&mut self) {
        self.session = Session::Restarted;
    }

    /// Call only after reconciling the bound account under the exclusive lock.
    pub fn reconciled(&mut self) {
        if self.session != Session::Restarted || self.binding.terms.allow_restart {
            self.session = Session::Ready;
        }
    }

    pub fn check(&mut self, current: &Binding, now_ms: i64, checks: Checks) -> Access {
        use Access::*;
        use Block::*;
        let terms = self.binding.terms;
        if self.revoked {
            return ReadOnly(Revoked);
        }
        if now_ms < self.last_ms {
            self.reconnect();
            return ReadOnly(ClockRollback);
        }
        self.last_ms = now_ms;
        if now_ms >= terms.expires_ms {
            return ReadOnly(Expired);
        }
        if current != &self.binding {
            self.reconnect();
            return ReadOnly(BindingChanged);
        }
        if self.session == Session::Restarted && !terms.allow_restart {
            return ReadOnly(RestartDenied);
        }
        if !checks.exclusive {
            self.reconnect();
            return ReadOnly(MissingLock);
        }
        if !checks.outcomes_known {
            self.reconnect();
        }
        if now_ms >= terms.expires_ms.saturating_sub(terms.cleanup_ms) {
            return CancelOnly(Cleanup);
        }
        match self.intent {
            Intent::Paused => CancelOnly(Paused),
            Intent::Stopped => CancelOnly(Stopped),
            Intent::Running if !checks.outcomes_known => CancelOnly(UnknownOutcome),
            Intent::Running if self.session != Session::Ready => CancelOnly(Unreconciled),
            Intent::Running if !checks.market_fresh => CancelOnly(StaleMarket),
            Intent::Running => Trading,
        }
    }
}

/// One durable row per signer, shared across accounts and grants. Reserve under
/// the signer lock and commit with the intent before using the returned number.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Nonce {
    last_ms: i64,
    last_nonce: u64,
}

impl Nonce {
    pub(crate) fn last_reservation(&self) -> i64 {
        self.last_ms
    }

    pub fn reserve(&mut self, now_ms: i64) -> Result<u64, AuthorityError> {
        if now_ms < self.last_ms || now_ms < 0 {
            return Err(AuthorityError::Clock);
        }
        let now = now_ms as u64;
        let next = self
            .last_nonce
            .checked_add(1)
            .ok_or(AuthorityError::Nonce)?
            .max(now);
        if next - now >= 86_400_000 {
            return Err(AuthorityError::Nonce);
        }
        self.last_ms = now_ms;
        self.last_nonce = next;
        Ok(next)
    }
}

const DELAYS_MS: [i64; 5] = [10_000, 60_000, 600_000, 600_000, 600_000];

/// One row per unresolved action. Persist before querying. Remove only after
/// verified settlement. No transition can authorize a replacement order.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Backoff {
    attempts: u8,
    next_ms: i64,
}

#[must_use]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Probe {
    WaitUntil(i64),
    Query(u8),
    QueryAndAlert,
}

impl Backoff {
    pub fn unknown(now_ms: i64) -> Result<Self, AuthorityError> {
        if now_ms < 0 {
            return Err(AuthorityError::Clock);
        }
        Ok(Self {
            attempts: 0,
            next_ms: now_ms
                .checked_add(DELAYS_MS[0])
                .ok_or(AuthorityError::Clock)?,
        })
    }

    pub fn exhausted(&self) -> bool {
        usize::from(self.attempts) >= DELAYS_MS.len()
    }

    /// The original submission is not a retry. After five queries keep alerting
    /// and checking at the final cadence, without resetting or catching up in bursts.
    pub fn poll(&mut self, now_ms: i64) -> Result<Probe, AuthorityError> {
        if now_ms < 0 || self.next_ms < 0 {
            return Err(AuthorityError::Clock);
        }
        if now_ms < self.next_ms {
            return Ok(Probe::WaitUntil(self.next_ms));
        }
        let exhausted = self.exhausted();
        let attempts = if exhausted {
            self.attempts
        } else {
            self.attempts + 1
        };
        let delay = DELAYS_MS[usize::from(attempts).min(DELAYS_MS.len() - 1)];
        self.next_ms = now_ms.checked_add(delay).ok_or(AuthorityError::Clock)?;
        self.attempts = attempts;
        Ok(if exhausted {
            Probe::QueryAndAlert
        } else {
            Probe::Query(attempts)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Access::*;
    use Block::*;
    use Network::{Mainnet, Testnet};

    const ACCOUNT: &str = "0xabcdef0000000000000000000000000000000001";
    const OTHER: &str = "0xabcdef0000000000000000000000000000000002";
    const TERMS: Terms = Terms {
        expires_ms: 4_000_000,
        cleanup_ms: 60_000,
        allow_restart: true,
    };
    const OK: Checks = Checks {
        exclusive: true,
        market_fresh: true,
        outcomes_known: true,
    };

    fn binding(terms: Terms) -> Binding {
        Binding::new(Testnet, ACCOUNT, "H1", b"fixture", terms).unwrap()
    }

    fn grant(b: &Binding) -> Authority {
        Preview::new(b.clone(), 0).unwrap().approve(b, 0).unwrap()
    }

    fn restore<T: Serialize + serde::de::DeserializeOwned>(state: &T) -> T {
        serde_json::from_slice(&serde_json::to_vec(state).unwrap()).unwrap()
    }

    #[test]
    fn range_adoption_carries_existing_permission_without_resetting_it() {
        let old = Binding::new(Mainnet, ACCOUNT, "H/2-live/1", b"fixture", TERMS).unwrap();
        let target =
            Binding::new(Mainnet, ACCOUNT, crate::range::VERSION, b"fixture", TERMS).unwrap();
        let mut a = grant(&old);
        let mut changed = target.clone();
        changed.terms.expires_ms += 1000;
        assert!(a.adopt_range(&changed, 1).is_err());
        changed = target.clone();
        changed.config_sha256[1] ^= 1;
        assert!(a.adopt_range(&changed, 1).is_err());
        assert!(a.adopt_range(&target, TERMS.expires_ms - 1).is_err());
        a.pause();
        assert!(a.adopt_range(&target, 1).is_err());
        a.resume();
        a.adopt_range(&target, 1).unwrap();
        assert_ne!(a.check(&target, 2, OK), Trading);
        a.reconciled();
        assert_eq!(a.check(&target, 3, OK), Trading);
        assert!(a.adopt_range(&target, 4).is_err());
        let mut revoked = grant(&old);
        revoked.revoke();
        assert!(revoked.adopt_range(&target, 1).is_err());
    }

    #[test]
    fn preview_is_short_lived_but_grant_is_independent() {
        let b = binding(TERMS);
        for (created, end) in [
            (0, 600_000),
            (BAR_MS - 1, BAR_MS),
            (BAR_MS, BAR_MS + 600_000),
        ] {
            let preview = Preview::new(b.clone(), created).unwrap();
            assert_eq!(preview.valid_until_ms(), end);
            assert!(restore(&preview).approve(&b, created - 1).is_err());
            assert!(restore(&preview).approve(&b, end).is_err());
            let mut a = preview.approve(&b, end - 1).unwrap();
            assert_eq!(a.check(&b, end, OK), CancelOnly(Unreconciled));
            a.reconciled();
            assert_eq!(a.check(&b, end, OK), Trading);
        }
        assert!(Preview::new(b, TERMS.expires_ms).is_err());
    }

    #[test]
    fn bindings_are_checked_at_approval_and_dispatch() {
        let b = binding(TERMS);
        for invalid in [
            "",
            "0x1234",
            "0x0000000000000000000000000000000000000000",
            "0xgggggg0000000000000000000000000000000001",
        ] {
            assert!(Binding::new(Testnet, invalid, "H1", b"fixture", TERMS).is_err());
        }
        assert!(Binding::new(Testnet, ACCOUNT, " ", b"fixture", TERMS).is_err());
        assert!(Binding::new(Testnet, ACCOUNT, "H1", b"", TERMS).is_err());
        assert!(
            Binding::new(
                Testnet,
                ACCOUNT,
                "H1",
                b"fixture",
                Terms {
                    cleanup_ms: 0,
                    ..TERMS
                }
            )
            .is_err()
        );
        assert!(!serde_json::to_string(&b).unwrap().contains(ACCOUNT));
        for other in [
            Binding::new(Mainnet, ACCOUNT, "H1", b"fixture", TERMS).unwrap(),
            Binding::new(Testnet, OTHER, "H1", b"fixture", TERMS).unwrap(),
            Binding::new(Testnet, ACCOUNT, "H2", b"fixture", TERMS).unwrap(),
            Binding::new(Testnet, ACCOUNT, "H1", b"different signer or budget", TERMS).unwrap(),
            binding(Terms {
                allow_restart: false,
                ..TERMS
            }),
            binding(Terms {
                cleanup_ms: 1,
                ..TERMS
            }),
            binding(Terms {
                expires_ms: i64::MAX,
                ..TERMS
            }),
        ] {
            let preview = Preview::new(b.clone(), 0).unwrap();
            assert!(preview.approve(&other, 0).is_err());
            let mut a = grant(&b);
            a.reconciled();
            assert_eq!(a.check(&other, 1, OK), ReadOnly(BindingChanged));
            assert_eq!(a.check(&b, 1, OK), CancelOnly(Unreconciled));
        }
    }

    #[test]
    fn restart_preserves_intent_and_requires_fresh_proof() {
        let b = binding(TERMS);
        let mut a = grant(&b);
        a.reconciled();
        a.reconnect();
        assert_eq!(a.check(&b, 1, OK), CancelOnly(Unreconciled));
        a.reconciled();
        a = restore(&a);
        assert_eq!(a.check(&b, 1, OK), CancelOnly(Unreconciled));
        a.reconciled();
        assert_eq!(a.check(&b, 1, OK), Trading);
        a.pause();
        a = restore(&a);
        a.reconciled();
        assert_eq!(a.intent(), Intent::Paused);
        assert_eq!(a.check(&b, 1, OK), CancelOnly(Paused));
        a.resume();
        assert_eq!(a.check(&b, 1, OK), CancelOnly(Unreconciled));
        a.reconciled();
        assert_eq!(a.check(&b, 1, OK), Trading);
        a.stop();
        a = restore(&a);
        a.pause();
        a.resume();
        a.reconciled();
        assert_eq!(a.check(&b, 1, OK), CancelOnly(Stopped));
        a.revoke();
        assert_eq!(restore(&a).check(&b, 1, OK), ReadOnly(Revoked));
    }

    #[test]
    fn no_automatic_restart_cannot_be_bypassed_by_reconnection() {
        let b = binding(Terms {
            allow_restart: false,
            ..TERMS
        });
        let mut a = grant(&b);
        a.reconciled();
        assert_eq!(a.check(&b, 1, OK), Trading);
        a.reconnect();
        a.reconciled();
        assert_eq!(a.check(&b, 1, OK), Trading);
        a.restart();
        a.reconnect();
        a.reconciled();
        assert_eq!(a.check(&b, 1, OK), ReadOnly(RestartDenied));
        assert_eq!(restore(&a).check(&b, 1, OK), ReadOnly(RestartDenied));
    }

    #[test]
    fn cleanup_expiry_and_clock_high_water_survive_disconnects() {
        let b = binding(TERMS);
        let mut a = grant(&b);
        let end = TERMS.expires_ms;
        let cleanup = end - TERMS.cleanup_ms;
        a.reconciled();
        assert_eq!(a.check(&b, cleanup - 1, OK), Trading);
        assert_eq!(a.check(&b, cleanup, OK), CancelOnly(Cleanup));
        assert_eq!(a.check(&b, cleanup - 1, OK), ReadOnly(ClockRollback));
        a.reconnect();
        a = restore(&a);
        assert_eq!(a.check(&b, end, OK), ReadOnly(Expired));
        a = restore(&a);
        a.reconciled();
        assert_eq!(a.check(&b, 0, OK), ReadOnly(ClockRollback));
        assert_eq!(a.check(&b, end + 1, OK), ReadOnly(Expired));
    }

    #[test]
    fn lock_gates_both_actions_but_stale_data_only_blocks_additions() {
        let b = binding(TERMS);
        let mut a = grant(&b);
        a.reconciled();
        assert_eq!(a.check(&b, 1, Checks::default()), ReadOnly(MissingLock));
        assert_eq!(a.check(&b, 1, OK), CancelOnly(Unreconciled));
        a.reconciled();
        assert_eq!(
            a.check(
                &b,
                1,
                Checks {
                    market_fresh: false,
                    ..OK
                }
            ),
            CancelOnly(StaleMarket)
        );
        assert_eq!(
            a.check(
                &b,
                1,
                Checks {
                    outcomes_known: false,
                    ..OK
                }
            ),
            CancelOnly(UnknownOutcome)
        );
        assert_eq!(a.check(&b, 1, OK), CancelOnly(Unreconciled));
    }

    #[test]
    fn signer_nonce_never_reuses_a_number() {
        let mut nonce = Nonce::default();
        assert_eq!(nonce.reserve(100), Ok(100));
        nonce = restore(&nonce);
        assert_eq!(nonce.reserve(100), Ok(101));
        assert_eq!(nonce.reserve(99), Err(AuthorityError::Clock));
        assert_eq!(nonce.reserve(101), Ok(102));
        assert_eq!(nonce.reserve(200), Ok(200));
        nonce.last_nonce = 200 + 86_400_000 - 1;
        assert_eq!(nonce.reserve(200), Err(AuthorityError::Nonce));
        nonce.last_nonce = u64::MAX;
        assert_eq!(nonce.reserve(200), Err(AuthorityError::Nonce));
    }

    #[test]
    fn unknown_actions_only_schedule_queries_even_after_exhaustion() {
        let mut pending = Backoff::unknown(0).unwrap();
        for (i, due) in [10_000, 70_000, 670_000, 1_270_000, 1_870_000]
            .into_iter()
            .enumerate()
        {
            pending = restore(&pending);
            assert!(!pending.exhausted());
            assert_eq!(pending.poll(due - 1), Ok(Probe::WaitUntil(due)));
            assert_eq!(pending.poll(due), Ok(Probe::Query(i as u8 + 1)));
        }
        pending = restore(&pending);
        assert!(pending.exhausted());
        assert_eq!(pending.poll(1_870_000), Ok(Probe::WaitUntil(2_470_000)));
        assert_eq!(pending.poll(5_000_000), Ok(Probe::QueryAndAlert));
        assert_eq!(pending.poll(5_000_000), Ok(Probe::WaitUntil(5_600_000)));
        assert!(pending.exhausted());
        assert_eq!(pending.poll(i64::MAX), Err(AuthorityError::Clock));
        assert!(Backoff::unknown(i64::MAX).is_err());
    }
}
