use std::time::Duration;

use context_api::{
    Eta,
    ProgressPhase,
    ProgressSnapshot,
    util::time::approx,
};

/// A line layout taking the (possibly shortened) label.
type Layout<'a> = Box<dyn Fn(&str) -> String + 'a>;

/// Length of the full bar.
const BAR_WIDTH: usize = 20;
/// The bar is dropped rather than drawn shorter than this.
const MIN_BAR: usize = 5;
/// Labels are not shortened below this before less important parts go.
const MIN_LABEL: usize = 8;
/// Chars of the widest ETA text (`estimating…`).
const ETA_WIDTH: usize = 11;

/// One progress line of at most `width` chars (§5 of the read progress
/// plan). Parts go in this order when the line is too wide: the bar
/// shrinks, then is dropped; then the label is shortened in the middle;
/// then the char counts, the elapsed time and the wide spacing go.
pub fn render_line(
    snapshot: &ProgressSnapshot,
    spinner: char,
    width: usize,
) -> String {
    let done = number(snapshot.done);
    let elapsed = elapsed(snapshot.elapsed);
    let line = match snapshot.phase {
        ProgressPhase::Saving | ProgressPhase::Finishing => {
            let what = if snapshot.phase == ProgressPhase::Saving {
                "saving graph…"
            } else {
                "finishing…"
            };
            [
                format!("{spinner} {what}  {done} chars  {elapsed}"),
                format!("{spinner} {what}  {elapsed}"),
                format!("{spinner} {what}"),
            ]
            .into_iter()
            .find(|line| line.chars().count() <= width)
        },
        ProgressPhase::Reading => reading_line(snapshot, spinner, &done, &elapsed, width),
    };
    line.unwrap_or_else(|| format!("{spinner} …"))
        .chars()
        .take(width)
        .collect()
}

fn reading_line(
    snapshot: &ProgressSnapshot,
    spinner: char,
    done: &str,
    elapsed: &str,
    width: usize,
) -> Option<String> {
    let prefix = match snapshot.input {
        Some(input) if snapshot.inputs > 1 =>
            format!("{}/{} ", input + 1, snapshot.inputs),
        _ => String::new(),
    };
    let label = snapshot.label.as_deref().unwrap_or("reading");
    let percent = snapshot.percent();
    let counts = format!("{done}/{} chars", number(snapshot.total));
    let eta = match snapshot.eta {
        Eta::Estimating => "estimating…".to_string(),
        Eta::Stalled => "?".to_string(),
        Eta::Remaining(remaining) => approx(remaining),
    };
    // The bar's width is chosen with the fields of varying length at their
    // widest, so it stays the same while the counts, time and ETA change.
    let total = number(snapshot.total);
    let widest = format!(
        "{}/{total} chars  {:>7}  ETA {:ETA_WIDTH$}",
        " ".repeat(total.chars().count()),
        "",
        ""
    );
    let (prefix, counts, eta) = (&prefix, &counts, &eta);
    let with_bar = |bar: usize, fields: &str| {
        let filled = bar_fill(snapshot.done, snapshot.total, bar);
        let bar = format!("{}{}", "#".repeat(filled), "-".repeat(bar - filled));
        format!("{spinner} {prefix}{label}  [{bar}] {percent:>3}%  {fields}")
    };
    let fields = format!("{counts}  {elapsed}  ETA {eta}");
    let without_bar: [Layout<'_>; 3] = [
        Box::new(|label| format!("{spinner} {prefix}{label}  {percent}%  {counts}  {elapsed}  ETA {eta}")),
        Box::new(|label| format!("{spinner} {prefix}{label}  {percent}%  {elapsed}  ETA {eta}")),
        Box::new(|label| format!("{spinner} {prefix}{label} {percent}% ETA {eta}")),
    ];
    let fits = |line: &String| line.chars().count() <= width;
    for bar in (MIN_BAR..=BAR_WIDTH).rev() {
        if fits(&with_bar(bar, &widest)) {
            return Some(with_bar(bar, &fields));
        }
    }
    for layout in &without_bar {
        let line = layout(label);
        if fits(&line) {
            return Some(line);
        }
    }
    let room = |layout: &dyn Fn(&str) -> String| width.checked_sub(layout("").chars().count());
    for layout in &without_bar {
        if let Some(room) = room(layout.as_ref())
            && room >= MIN_LABEL
        {
            return Some(layout(&shorten_middle(label, room)));
        }
    }
    let compact = &without_bar[2];
    room(compact.as_ref())
        .filter(|&room| room > 0)
        .map(|room| compact(&shorten_middle(label, room)))
}

/// `#` cells of a `width` bar; full only when everything is read.
fn bar_fill(
    done: usize,
    total: usize,
    width: usize,
) -> usize {
    if total == 0 || done >= total {
        return if total == 0 { 0 } else { width };
    }
    let filled = (done as f64 / total as f64 * width as f64).round() as usize;
    filled.min(width - 1)
}

/// `text` shortened to `max` chars by replacing its middle with `…`
/// (keeping more of the end, where file extensions and numbers are).
pub(super) fn shorten_middle(
    text: &str,
    max: usize,
) -> String {
    let len = text.chars().count();
    if len <= max {
        return text.to_string();
    }
    if max == 0 {
        return String::new();
    }
    let keep = max - 1;
    let head = keep / 3;
    let tail = keep - head;
    let mut out: String = text.chars().take(head).collect();
    out.push('…');
    out.extend(text.chars().skip(len - tail));
    out
}

/// `1234567` → `1 234 567`.
pub(super) fn number(value: usize) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(' ');
        }
        out.push(digit);
    }
    out
}

/// Elapsed time: `0m 12s`, `6m 18s`, `1h 05m`.
pub(super) fn elapsed(duration: Duration) -> String {
    let secs = duration.as_secs();
    if secs < 3600 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else {
        format!("{}h {:02}m", secs / 3600, secs % 3600 / 60)
    }
}
