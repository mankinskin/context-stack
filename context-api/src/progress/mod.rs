//! The client's view of request progress.

mod view;

pub use view::ProgressView;

use std::sync::{
    OnceLock,
    atomic::{
        AtomicU64,
        Ordering,
    },
};

/// A request id unlikely to collide with other clients' (process id in the
/// high half) and never repeated within this process.
pub fn unique_request_id() -> u64 {
    static BASE: OnceLock<u64> = OnceLock::new();
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let base = *BASE.get_or_init(|| {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or_default();
        u64::from(nanos)
    });
    let low = base.wrapping_add(COUNTER.fetch_add(1, Ordering::Relaxed)) & 0xFFFF_FFFF;
    (u64::from(std::process::id()) << 32) | low
}
