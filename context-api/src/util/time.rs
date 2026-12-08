//! Time: the unix clock and the text of durations.

use std::time::{
    SystemTime,
    UNIX_EPOCH,
};

pub use crate::display::time::approx;

/// Milliseconds since the unix epoch (`0` if the clock is before it).
pub fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_ms_is_after_2020() {
        assert!(unix_ms() > 1_577_836_800_000);
    }
}
