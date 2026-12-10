//! The text of amounts: `18.2 of 24.0 MB`, `3.1M of 12.0M chars`.

use crate::event::{
    Amount,
    ProgressUnit,
};

const BYTE_UNITS: [&str; 4] = ["B", "kB", "MB", "GB"];
const CHAR_SUFFIXES: [&str; 4] = ["", "k", "M", "G"];

/// The index of the largest step (1000 per step) not above `total`.
fn step(total: u64) -> usize {
    let mut step = 0;
    let mut scale = 1000;
    while step + 1 < BYTE_UNITS.len() && total >= scale {
        step += 1;
        scale *= 1000;
    }
    step
}

fn scaled(
    value: u64,
    step: usize,
) -> String {
    match step {
        0 => value.to_string(),
        _ => format!("{:.1}", value as f64 / 1000f64.powi(step as i32)),
    }
}

/// `done of total` in the unit of `total`. Byte amounts of loading and
/// saving have no partial counts (done is 0 while they run), so only the
/// total is shown for them.
pub fn amount_text(amount: &Amount) -> String {
    let step = step(amount.total);
    match amount.unit {
        ProgressUnit::Bytes if amount.done == 0 => {
            format!("{} {}", scaled(amount.total, step), BYTE_UNITS[step])
        },
        ProgressUnit::Bytes => format!(
            "{} of {} {}",
            scaled(amount.done, step),
            scaled(amount.total, step),
            BYTE_UNITS[step]
        ),
        ProgressUnit::Chars => {
            let suffix = CHAR_SUFFIXES[step];
            format!(
                "{}{suffix} of {}{suffix} chars",
                scaled(amount.done, step),
                scaled(amount.total, step)
            )
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn amount(
        done: u64,
        total: u64,
        unit: ProgressUnit,
    ) -> String {
        amount_text(&Amount { done, total, unit })
    }

    #[test]
    fn amount_table() {
        assert_eq!(amount(18_200_000, 24_000_000, ProgressUnit::Bytes), "18.2 of 24.0 MB");
        assert_eq!(amount(0, 24_000_000, ProgressUnit::Bytes), "24.0 MB");
        assert_eq!(amount(512, 900, ProgressUnit::Bytes), "512 of 900 B");
        assert_eq!(amount(3_100_000, 12_000_000, ProgressUnit::Chars), "3.1M of 12.0M chars");
        assert_eq!(amount(0, 12_000, ProgressUnit::Chars), "0.0k of 12.0k chars");
        assert_eq!(amount(5, 40, ProgressUnit::Chars), "5 of 40 chars");
    }
}
