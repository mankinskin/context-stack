//! The text of durations: one exact formatter for every client.

use std::time::Duration;

/// A duration for people, exact and never rounded (D17 of the daemon
/// redesign):
///
/// | Duration        | Text         |
/// |-----------------|--------------|
/// | below 1 s       | `0.4s` (tenths, truncated) |
/// | below 1 min     | `47s`        |
/// | below 1 h       | `2m 03s`     |
/// | from 1 h        | `1h 02m 03s` |
///
/// From one second on, fractions of a second are truncated (`59.9 s` is
/// `59s`); no larger steps are taken.
pub fn duration_text(duration: Duration) -> String {
    let secs = duration.as_secs();
    match (secs / 3600, secs / 60 % 60, secs % 60) {
        (0, 0, 0) => format!("0.{}s", duration.subsec_millis() / 100),
        (0, 0, s) => format!("{s}s"),
        (0, m, s) => format!("{m}m {s:02}s"),
        (h, m, s) => format!("{h}h {m:02}m {s:02}s"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_text_table() {
        for (ms, text) in [
            (0, "0.0s"),
            (400, "0.4s"),
            (999, "0.9s"),
            (1_000, "1s"),
            (47_000, "47s"),
            (59_900, "59s"),
            (60_000, "1m 00s"),
            (61_000, "1m 01s"),
            (123_000, "2m 03s"),
            (3_599_000, "59m 59s"),
            (3_600_000, "1h 00m 00s"),
            (3_661_000, "1h 01m 01s"),
            (3_723_000, "1h 02m 03s"),
        ] {
            assert_eq!(duration_text(Duration::from_millis(ms)), text, "{ms} ms");
        }
    }
}
