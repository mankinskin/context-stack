//! The reader's split of a text into items.

use crate::types::Split;

/// Call `f` with the label, text and end offset (in bytes of `text`) of every
/// item `text` splits into, in reader order (shared by the daemon's read and
/// `progress::plan_read`).
pub fn split_each(
    label: &str,
    text: &str,
    split: Split,
    mut f: impl FnMut(String, &str, usize),
) {
    match split {
        Split::None => f(label.to_string(), text, text.len()),
        Split::Lines => text
            .lines()
            .enumerate()
            .filter(|(_, line)| !line.trim().is_empty())
            .for_each(|(n, line)| f(format!("{label}:{}", n + 1), line, end_of(text, line))),
        Split::Paragraphs => {
            let mut start: Option<usize> = None;
            let mut lines: Vec<&str> = Vec::new();
            let mut end = 0;
            for (n, line) in text.lines().chain(std::iter::once("")).enumerate() {
                if line.trim().is_empty() {
                    if let Some(first) = start.take() {
                        f(format!("{label}:{}", first + 1), &lines.join("\n"), end);
                        lines.clear();
                    }
                } else {
                    start.get_or_insert(n);
                    lines.push(line);
                    end = end_of(text, line);
                }
            }
        },
    }
}

/// End offset of `line`, a subslice of `text`.
fn end_of(
    text: &str,
    line: &str,
) -> usize {
    line.as_ptr() as usize - text.as_ptr() as usize + line.len()
}
