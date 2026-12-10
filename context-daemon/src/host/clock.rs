//! The injectable clock and the timing settings of a host.

use std::time::{
    Duration,
    Instant,
};

use context_api::util::time::unix_ms;

/// Source of time, injectable so tests can shorten waits and expiries.
pub trait Clock: Send + Sync {
    fn now(&self) -> Instant;
    /// Unix milliseconds at [`Self::now`].
    fn unix_ms(&self) -> u64;
}

/// The system clock.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn unix_ms(&self) -> u64 {
        unix_ms()
    }
}

/// Expiry times of a [`Host`](super::Host).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostTiming {
    /// `--lease-idle`: implicit leases, and tenants without an open event
    /// channel, end after this long without a request.
    pub lease_idle: Duration,
    /// `--exclusive-idle`: an exclusive lease ends after this long without
    /// a request from its holder.
    pub exclusive_idle: Duration,
    /// `--graph-idle`: an unleased graph is unloaded after this long
    /// unused (by [`Host::reap`](super::Host::reap)).
    pub graph_idle: Duration,
    /// Longest sleep of a waiting request before it looks again.
    pub poll: Duration,
    /// `wait` events of one request are at least this far apart.
    pub wait_events: Duration,
    /// Interval between snapshots of running and blocked requests.
    pub progress: Duration,
}

impl Default for HostTiming {
    fn default() -> Self {
        Self {
            lease_idle: Duration::from_secs(10 * 60),
            exclusive_idle: Duration::from_secs(5 * 60),
            graph_idle: Duration::from_secs(10 * 60),
            poll: Duration::from_millis(250),
            wait_events: Duration::from_secs(1),
            progress: Duration::from_secs(1),
        }
    }
}
