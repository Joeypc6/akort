use std::sync::{Arc, Mutex, RwLock, TryLockError};

use crate::clock::Clock;
use crate::config::Config;
use crate::metrics::Metrics;
use crate::push::{PushSink, PushStore};
use crate::ratelimit::RateLimiter;
use crate::rendezvous::RendezvousStore;
use crate::revocation::RevocationStore;
use crate::tunnel::TunnelHub;
use crate::wakeup::WakeupNonces;
use crate::wire::PrivacyMode;

const LOCK_PROBE_ATTEMPTS: usize = 8;

/// True when the mutex is neither poisoned nor held across a bounded number of retries.
pub fn lock_healthy<T>(mutex: &Mutex<T>) -> bool {
    for _ in 0..LOCK_PROBE_ATTEMPTS {
        match mutex.try_lock() {
            Ok(_) => return true,
            Err(TryLockError::Poisoned(_)) => return false,
            Err(TryLockError::WouldBlock) => std::thread::yield_now(),
        }
    }
    false
}

/// All in-memory state; nothing is persisted (a restart drops everything).
pub struct AppState {
    pub config: Config,
    pub clock: Arc<dyn Clock>,
    pub metrics: Arc<Metrics>,
    pub push_sink: Arc<dyn PushSink>,
    pub started_at_ms: u64,
    pub rendezvous: RendezvousStore,
    pub rate_limiter: RateLimiter,
    pub tunnel: TunnelHub,
    pub push: PushStore,
    pub wakeup_nonces: WakeupNonces,
    pub revocations: RevocationStore,
    wake_policy: RwLock<PrivacyMode>,
}

impl AppState {
    pub fn new(config: Config, clock: Arc<dyn Clock>, push_sink: Arc<dyn PushSink>) -> Self {
        let started_at_ms = clock.now_ms();
        Self {
            rendezvous: RendezvousStore::new(config.rendezvous_max),
            rate_limiter: RateLimiter::new(),
            tunnel: TunnelHub::new(),
            push: PushStore::new(),
            wakeup_nonces: WakeupNonces::new(),
            revocations: RevocationStore::new(),
            wake_policy: RwLock::new(config.wake_policy),
            metrics: Arc::new(Metrics::new()),
            config,
            clock,
            push_sink,
            started_at_ms,
        }
    }

    /// Ready = push sink ready AND every in-memory store lock is acquirable and unpoisoned.
    pub fn ready(&self) -> bool {
        self.push_sink.ready() && self.stores_responsive()
    }

    fn stores_responsive(&self) -> bool {
        self.rendezvous.responsive()
            && self.rate_limiter.responsive()
            && self.tunnel.responsive()
            && self.push.responsive()
            && self.wakeup_nonces.responsive()
            && self.revocations.responsive()
    }

    pub fn now_ms(&self) -> u64 {
        self.clock.now_ms()
    }

    pub fn uptime_secs(&self) -> u64 {
        self.now_ms().saturating_sub(self.started_at_ms) / 1000
    }

    pub fn wake_policy(&self) -> PrivacyMode {
        *self.wake_policy.read().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set_wake_policy(&self, mode: PrivacyMode) {
        *self.wake_policy.write().unwrap_or_else(|e| e.into_inner()) = mode;
    }
}
