//! The text of durations.

use std::time::Duration;

/// An estimate with exact numbers: below a minute in seconds (`~40s`),
/// below an hour in minutes and seconds (`~2m 03s`), above in hours and
/// minutes (`~1h 05m`). Fractions of a second are dropped.
pub fn approx(duration: Duration) -> String {
    let secs = duration.as_secs();
    match (secs / 3600, secs / 60 % 60, secs % 60) {
        (0, 0, s) => format!("~{s}s"),
        (0, m, s) => format!("~{m}m {s:02}s"),
        (h, m, _) => format!("~{h}h {m:02}m"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approx_shows_exact_numbers() {
        let text = |secs| approx(Duration::from_secs(secs));
        assert_eq!(text(0), "~0s");
        assert_eq!(text(42), "~42s");
        assert_eq!(text(60), "~1m 00s");
        assert_eq!(text(123), "~2m 03s");
        assert_eq!(text(3_598), "~59m 58s");
        assert_eq!(text(3_900), "~1h 05m");
        assert_eq!(approx(Duration::from_millis(1_999)), "~1s");
    }
}
