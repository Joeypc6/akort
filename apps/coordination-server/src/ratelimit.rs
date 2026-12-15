//! Per-IP token bucket (rendezvous + revocation POST) plus miss-driven exponential lockout (rendezvous).

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Mutex;

use actix_web::HttpRequest;

use crate::error::ApiError;
use crate::metrics::Counter;
use crate::state::{AppState, lock_healthy};

pub const BUCKET_CAPACITY: u32 = 30;
pub const BUCKET_REFILL_WINDOW_MS: u64 = 60_000;
pub const MISS_WINDOW_MS: u64 = 60_000;
pub const MISS_THRESHOLD: usize = 5;
pub const LOCKOUT_BASE_SECS: u64 = 1;
pub const LOCKOUT_CAP_SECS: u64 = 900;
pub const LOCKOUT_DECAY_MS: u64 = 3_600_000;
/// Tracked-IP bound; only fully idle entries are ever evicted, so a full table turns new IPs away.
pub const MAX_TRACKED_IPS: usize = 65_536;
const FULL_SWEEP_INTERVAL_MS: u64 = 1_000;

fn ceil_secs(ms: u64) -> u64 {
    ms.div_ceil(1000).max(1)
}

fn lockout_secs(lockout_count: u32) -> u64 {
    let shift = lockout_count.saturating_sub(1).min(32);
    LOCKOUT_BASE_SECS
        .saturating_mul(1u64 << shift)
        .min(LOCKOUT_CAP_SECS)
}

#[derive(Debug)]
struct IpState {
    tokens: f64,
    last_refill_ms: u64,
    misses: VecDeque<u64>,
    lockout_count: u32,
    locked_until_ms: u64,
    last_violation_ms: u64,
}

impl IpState {
    fn new(now_ms: u64) -> Self {
        Self {
            tokens: f64::from(BUCKET_CAPACITY),
            last_refill_ms: now_ms,
            misses: VecDeque::new(),
            lockout_count: 0,
            locked_until_ms: 0,
            last_violation_ms: 0,
        }
    }

    fn refill_rate_per_ms() -> f64 {
        f64::from(BUCKET_CAPACITY) / BUCKET_REFILL_WINDOW_MS as f64
    }

    /// Advances refill, prunes stale misses and decays the lockout count after 1h clean.
    fn settle(&mut self, now_ms: u64) {
        let elapsed = now_ms.saturating_sub(self.last_refill_ms);
        self.tokens = (self.tokens + elapsed as f64 * Self::refill_rate_per_ms())
            .min(f64::from(BUCKET_CAPACITY));
        self.last_refill_ms = self.last_refill_ms.max(now_ms);
        while self
            .misses
            .front()
            .is_some_and(|&t| now_ms.saturating_sub(t) >= MISS_WINDOW_MS)
        {
            self.misses.pop_front();
        }
        let clean_since = self.last_violation_ms.max(self.locked_until_ms);
        if self.lockout_count > 0 && now_ms.saturating_sub(clean_since) >= LOCKOUT_DECAY_MS {
            self.lockout_count = 0;
        }
    }

    fn locked_for_ms(&self, now_ms: u64) -> u64 {
        self.locked_until_ms.saturating_sub(now_ms)
    }

    /// Bucket full, no misses in window, no lockout history in decay: indistinguishable from fresh.
    fn is_idle(&mut self, now_ms: u64) -> bool {
        self.settle(now_ms);
        self.locked_for_ms(now_ms) == 0
            && self.lockout_count == 0
            && self.misses.is_empty()
            && self.tokens >= f64::from(BUCKET_CAPACITY)
    }
}

#[derive(Debug, Default)]
struct Table {
    ips: HashMap<IpAddr, IpState>,
    last_full_sweep_ms: Option<u64>,
}

impl Table {
    /// Returns the IP's state, making room for a new entry; `None` when the table is saturated.
    fn entry(&mut self, ip: IpAddr, now_ms: u64) -> Option<&mut IpState> {
        if !self.ips.contains_key(&ip) && self.ips.len() >= MAX_TRACKED_IPS {
            self.make_room(now_ms);
            if self.ips.len() >= MAX_TRACKED_IPS {
                return None;
            }
        }
        let state = self.ips.entry(ip).or_insert_with(|| IpState::new(now_ms));
        state.settle(now_ms);
        Some(state)
    }

    fn make_room(&mut self, now_ms: u64) {
        if self
            .last_full_sweep_ms
            .is_some_and(|t| now_ms.saturating_sub(t) < FULL_SWEEP_INTERVAL_MS)
        {
            return;
        }
        self.last_full_sweep_ms = Some(now_ms);
        self.ips.retain(|_, s| !s.is_idle(now_ms));
    }
}

#[derive(Debug, Default)]
pub struct RateLimiter {
    ips: Mutex<Table>,
}

impl RateLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Spends one token; `Err(retry_after_secs)` when the bucket is empty or the IP is locked out.
    pub fn check(&self, ip: IpAddr, now_ms: u64) -> Result<(), u64> {
        let mut table = self.ips.lock().unwrap_or_else(|e| e.into_inner());
        let Some(state) = table.entry(ip, now_ms) else {
            return Err(ceil_secs(FULL_SWEEP_INTERVAL_MS));
        };
        let locked_ms = state.locked_for_ms(now_ms);
        if locked_ms > 0 {
            return Err(ceil_secs(locked_ms));
        }
        if state.tokens < 1.0 {
            let deficit_ms = ((1.0 - state.tokens) / IpState::refill_rate_per_ms()).ceil() as u64;
            return Err(ceil_secs(deficit_ms));
        }
        state.tokens -= 1.0;
        Ok(())
    }

    /// Counts a rendezvous 404; returns true when this miss starts a new lockout.
    pub fn record_miss(&self, ip: IpAddr, now_ms: u64) -> bool {
        let mut table = self.ips.lock().unwrap_or_else(|e| e.into_inner());
        let Some(state) = table.entry(ip, now_ms) else {
            return false;
        };
        state.last_violation_ms = now_ms;
        state.misses.push_back(now_ms);
        if state.misses.len() < MISS_THRESHOLD {
            return false;
        }
        state.misses.clear();
        state.lockout_count = state.lockout_count.saturating_add(1);
        state.locked_until_ms = now_ms.saturating_add(lockout_secs(state.lockout_count) * 1000);
        true
    }

    /// False when a panic poisoned the table or it is stuck held.
    pub fn responsive(&self) -> bool {
        lock_healthy(&self.ips)
    }

    #[cfg(test)]
    pub(crate) fn hold_for_test(&self) -> impl Sized + '_ {
        self.ips.lock().unwrap()
    }

    #[cfg(test)]
    fn tracked(&self) -> usize {
        self.ips.lock().unwrap().ips.len()
    }
}

/// Peer address, or `X-Forwarded-For` only when `COORD_TRUST_PROXY=1`.
pub fn client_ip(req: &HttpRequest, trust_proxy: bool) -> Option<IpAddr> {
    let forwarded = trust_proxy
        .then(|| req.headers().get("x-forwarded-for"))
        .flatten()
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .and_then(|v| v.trim().parse::<IpAddr>().ok());
    forwarded
        .or_else(|| req.peer_addr().map(|a| a.ip()))
        .map(|ip| ip.to_canonical())
}

/// Gate for every rendezvous route: resolves the IP, spends a token, counts `rate_limited`.
pub fn admit(state: &AppState, req: &HttpRequest) -> Result<IpAddr, ApiError> {
    // Peerless transports (e.g. unix sockets) share one bucket rather than bypassing limits.
    let ip = client_ip(req, state.config.trust_proxy).unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    state
        .rate_limiter
        .check(ip, state.now_ms())
        .map_err(|retry_after_secs| {
            state.metrics.inc(Counter::RateLimited);
            ApiError::RateLimited { retry_after_secs }
        })?;
    Ok(ip)
}

/// Records a GET miss and counts `rendezvous_lockouts` when a lockout starts.
pub fn record_miss(state: &AppState, ip: IpAddr) {
    if state.rate_limiter.record_miss(ip, state.now_ms()) {
        state.metrics.inc(Counter::RendezvousLockouts);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::testing::{TEST_START_MS, harness};
    use actix_web::test::TestRequest;

    const IP: IpAddr = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 7));

    fn miss_n(rl: &RateLimiter, n: usize, now_ms: u64) -> bool {
        (0..n).fold(false, |_, _| rl.record_miss(IP, now_ms))
    }

    #[test]
    fn bucket_allows_30_then_retries_after_refill() {
        let rl = RateLimiter::new();
        let t = TEST_START_MS;
        for _ in 0..30 {
            rl.check(IP, t).unwrap();
        }
        assert_eq!(rl.check(IP, t), Err(2));
        rl.check(IP, t + 2_000).unwrap();
        assert!(rl.check(IP, t + 2_000).is_err());
        let other = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 8));
        rl.check(other, t).unwrap();
    }

    #[test]
    fn lockout_escalates_and_caps() {
        let rl = RateLimiter::new();
        let mut t = TEST_START_MS;
        assert!(!miss_n(&rl, 4, t));
        assert!(rl.record_miss(IP, t));
        assert_eq!(rl.check(IP, t), Err(1));
        t += 1_000;
        rl.check(IP, t).unwrap();
        assert!(miss_n(&rl, 5, t));
        assert_eq!(rl.check(IP, t), Err(2));
        assert_eq!(rl.check(IP, t + 1_500), Err(1));
        for expected in [4, 8, 16, 32, 64, 128, 256, 512, 900, 900] {
            t += 900_000;
            assert!(miss_n(&rl, 5, t));
            assert_eq!(rl.check(IP, t), Err(expected));
        }
    }

    #[test]
    fn misses_outside_window_do_not_lock() {
        let rl = RateLimiter::new();
        let t = TEST_START_MS;
        assert!(!miss_n(&rl, 4, t));
        assert!(!rl.record_miss(IP, t + MISS_WINDOW_MS));
        rl.check(IP, t + MISS_WINDOW_MS).unwrap();
    }

    #[test]
    fn lockout_count_decays_after_clean_hour() {
        let rl = RateLimiter::new();
        let mut t = TEST_START_MS;
        assert!(miss_n(&rl, 5, t));
        t += 1_000;
        assert!(miss_n(&rl, 5, t));
        assert_eq!(rl.check(IP, t), Err(2));
        t += 2_000 + LOCKOUT_DECAY_MS - 1;
        assert!(miss_n(&rl, 5, t));
        assert_eq!(rl.check(IP, t), Err(4), "not yet clean for a full hour");
        t += 4_000 + LOCKOUT_DECAY_MS;
        assert!(miss_n(&rl, 5, t));
        assert_eq!(rl.check(IP, t), Err(1), "decayed back to first lockout");
    }

    #[test]
    fn table_evicts_idle_entries_when_full() {
        let rl = RateLimiter::new();
        let t = TEST_START_MS;
        for i in 0..MAX_TRACKED_IPS {
            let ip = IpAddr::V6(std::net::Ipv6Addr::from(i as u128 + 1));
            rl.check(ip, t).unwrap();
        }
        assert_eq!(rl.tracked(), MAX_TRACKED_IPS);
        rl.check(IP, t + BUCKET_REFILL_WINDOW_MS).unwrap();
        assert_eq!(rl.tracked(), 1);
    }

    #[test]
    fn saturated_table_keeps_locked_entries_and_fails_closed() {
        let rl = RateLimiter::new();
        let t = TEST_START_MS;
        for i in 0..MAX_TRACKED_IPS {
            let ip = IpAddr::V6(std::net::Ipv6Addr::from(i as u128 + 1));
            for _ in 0..MISS_THRESHOLD {
                rl.record_miss(ip, t);
            }
        }
        assert_eq!(rl.check(IP, t), Err(1));
        assert_eq!(rl.tracked(), MAX_TRACKED_IPS);
        assert_eq!(
            rl.check(IP, t + 1_000),
            Err(1),
            "expired lock still has decay history"
        );
        assert_eq!(rl.tracked(), MAX_TRACKED_IPS);
    }

    fn ip_n(i: usize) -> IpAddr {
        IpAddr::V6(std::net::Ipv6Addr::from(i as u128 + 1))
    }

    #[test]
    fn saturated_table_never_evicts_debt_miss_or_lockout_history() {
        let t = TEST_START_MS;
        let fill = |rl: &RateLimiter, prepare: &dyn Fn(&RateLimiter, IpAddr)| {
            for i in 0..MAX_TRACKED_IPS {
                prepare(rl, ip_n(i));
            }
            assert_eq!(rl.tracked(), MAX_TRACKED_IPS);
        };

        let debt = RateLimiter::new();
        fill(&debt, &|rl, ip| rl.check(ip, t).unwrap());
        assert_eq!(debt.check(IP, t + 100), Err(1), "bucket debt is kept");
        assert_eq!(debt.tracked(), MAX_TRACKED_IPS);

        let misses = RateLimiter::new();
        fill(&misses, &|rl, ip| {
            rl.record_miss(ip, t);
        });
        assert_eq!(
            misses.check(IP, t + MISS_WINDOW_MS - 1),
            Err(1),
            "miss history inside the window is kept"
        );
        assert_eq!(misses.tracked(), MAX_TRACKED_IPS);

        let lockouts = RateLimiter::new();
        fill(&lockouts, &|rl, ip| {
            for _ in 0..MISS_THRESHOLD {
                rl.record_miss(ip, t);
            }
        });
        let after_lock = t + 2 * BUCKET_REFILL_WINDOW_MS;
        assert_eq!(
            lockouts.check(IP, after_lock),
            Err(1),
            "lockout history inside decay is kept after the lock expires"
        );
        assert_eq!(lockouts.tracked(), MAX_TRACKED_IPS);
        lockouts
            .check(IP, t + LOCKOUT_DECAY_MS + BUCKET_REFILL_WINDOW_MS)
            .unwrap();
        assert_eq!(lockouts.tracked(), 1);
    }

    #[test]
    fn xff_is_trusted_only_when_configured() {
        let req = TestRequest::default()
            .peer_addr("198.51.100.1:4000".parse().unwrap())
            .insert_header(("x-forwarded-for", "192.0.2.9, 10.0.0.1"))
            .to_http_request();
        assert_eq!(
            client_ip(&req, false),
            Some("198.51.100.1".parse().unwrap())
        );
        assert_eq!(client_ip(&req, true), Some("192.0.2.9".parse().unwrap()));
        let garbage = TestRequest::default()
            .peer_addr("198.51.100.1:4000".parse().unwrap())
            .insert_header(("x-forwarded-for", "not-an-ip"))
            .to_http_request();
        assert_eq!(
            client_ip(&garbage, true),
            Some("198.51.100.1".parse().unwrap())
        );
        let mapped = TestRequest::default()
            .peer_addr("[::ffff:198.51.100.1]:4000".parse().unwrap())
            .to_http_request();
        assert_eq!(
            client_ip(&mapped, false),
            Some("198.51.100.1".parse().unwrap())
        );
    }

    #[test]
    fn admit_counts_rate_limited_and_record_miss_counts_lockouts() {
        let h = harness(Config::default());
        let req = TestRequest::default()
            .peer_addr("203.0.113.7:1".parse().unwrap())
            .to_http_request();
        let ip = admit(&h.state, &req).unwrap();
        for _ in 0..MISS_THRESHOLD {
            record_miss(&h.state, ip);
        }
        assert_eq!(h.state.metrics.get(Counter::RendezvousLockouts), 1);
        assert_eq!(
            admit(&h.state, &req).unwrap_err(),
            ApiError::RateLimited {
                retry_after_secs: 1
            }
        );
        assert_eq!(h.state.metrics.get(Counter::RateLimited), 1);
        h.clock.advance(1_000);
        admit(&h.state, &req).unwrap();
    }
}
