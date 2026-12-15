use std::fmt::Write;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

use crate::wire::WakeKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Counter {
    RendezvousCreated,
    RendezvousConsumed,
    RendezvousLockouts,
    RateLimited,
    TunnelFrames,
    TunnelBytes,
    Revocations,
}

impl Counter {
    const ALL: [Counter; 7] = [
        Counter::RendezvousCreated,
        Counter::RendezvousConsumed,
        Counter::RendezvousLockouts,
        Counter::RateLimited,
        Counter::TunnelFrames,
        Counter::TunnelBytes,
        Counter::Revocations,
    ];

    fn metric_name(self) -> &'static str {
        match self {
            Self::RendezvousCreated => "akort_coord_rendezvous_created_total",
            Self::RendezvousConsumed => "akort_coord_rendezvous_consumed_total",
            Self::RendezvousLockouts => "akort_coord_rendezvous_lockouts_total",
            Self::RateLimited => "akort_coord_rate_limited_total",
            Self::TunnelFrames => "akort_coord_tunnel_frames_total",
            Self::TunnelBytes => "akort_coord_tunnel_bytes_total",
            Self::Revocations => "akort_coord_revocations_total",
        }
    }
}

/// Process-wide counters. Labels are never IDs; only the coarse `wake_kind`.
#[derive(Debug, Default)]
pub struct Metrics {
    counters: [AtomicU64; 7],
    tunnel_connections: AtomicI64,
    wakeups: [AtomicU64; 4],
}

fn wake_index(kind: WakeKind) -> usize {
    match kind {
        WakeKind::NeedsYou => 0,
        WakeKind::WaveDone => 1,
        WakeKind::CiFailed => 2,
        WakeKind::Generic => 3,
    }
}

impl Metrics {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn inc(&self, counter: Counter) {
        self.add(counter, 1);
    }

    pub fn add(&self, counter: Counter, n: u64) {
        self.counters[counter as usize].fetch_add(n, Ordering::Relaxed);
    }

    pub fn get(&self, counter: Counter) -> u64 {
        self.counters[counter as usize].load(Ordering::Relaxed)
    }

    pub fn connection_opened(&self) {
        self.tunnel_connections.fetch_add(1, Ordering::Relaxed);
    }

    pub fn connection_closed(&self) {
        self.tunnel_connections.fetch_sub(1, Ordering::Relaxed);
    }

    pub fn tunnel_connections(&self) -> i64 {
        self.tunnel_connections.load(Ordering::Relaxed)
    }

    /// Records the effective (post-privacy) wake kind actually sent.
    pub fn record_wakeup(&self, kind: WakeKind) {
        self.wakeups[wake_index(kind)].fetch_add(1, Ordering::Relaxed);
    }

    pub fn wakeups(&self, kind: WakeKind) -> u64 {
        self.wakeups[wake_index(kind)].load(Ordering::Relaxed)
    }

    pub fn wakeups_total(&self) -> u64 {
        WakeKind::ALL.iter().map(|k| self.wakeups(*k)).sum()
    }

    pub fn render_prometheus(&self) -> String {
        let mut out = String::new();
        for counter in Counter::ALL {
            let name = counter.metric_name();
            let _ = writeln!(out, "# TYPE {name} counter\n{name} {}", self.get(counter));
        }
        let gauge = "akort_coord_tunnel_connections";
        let _ = writeln!(
            out,
            "# TYPE {gauge} gauge\n{gauge} {}",
            self.tunnel_connections()
        );
        let wake = "akort_coord_wakeups_total";
        let _ = writeln!(out, "# TYPE {wake} counter");
        for kind in WakeKind::ALL {
            let _ = writeln!(
                out,
                "{wake}{{wake_kind=\"{}\"}} {}",
                kind.as_str(),
                self.wakeups(kind)
            );
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counter_indices_match_all_order() {
        for (i, c) in Counter::ALL.iter().enumerate() {
            assert_eq!(*c as usize, i);
        }
    }

    #[test]
    fn renders_every_contract_metric() {
        let m = Metrics::new();
        m.inc(Counter::RendezvousCreated);
        m.add(Counter::TunnelBytes, 10);
        m.connection_opened();
        m.record_wakeup(WakeKind::Generic);
        let text = m.render_prometheus();
        for line in [
            "akort_coord_rendezvous_created_total 1",
            "akort_coord_rendezvous_consumed_total 0",
            "akort_coord_rendezvous_lockouts_total 0",
            "akort_coord_rate_limited_total 0",
            "akort_coord_tunnel_frames_total 0",
            "akort_coord_tunnel_bytes_total 10",
            "akort_coord_tunnel_connections 1",
            "akort_coord_wakeups_total{wake_kind=\"generic\"} 1",
            "akort_coord_wakeups_total{wake_kind=\"needs_you\"} 0",
            "akort_coord_revocations_total 0",
        ] {
            assert!(text.lines().any(|l| l == line), "missing {line}\n{text}");
        }
        assert_eq!(m.wakeups_total(), 1);
    }
}
