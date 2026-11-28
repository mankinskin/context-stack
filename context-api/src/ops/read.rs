//! Read inputs into a graph (the only mutation).

use std::{
    fs,
    path::{
        Path,
        PathBuf,
    },
    time::{
        Duration,
        Instant,
    },
};

use context_read::{
    Step,
    StepKind as ReadStepKind,
};
use context_trace::positioned::{
    PositionedGraph,
    PositionedGraphRef,
};

use super::text;
use crate::{
    error::ApiError,
    event::{
        Event,
        ReadPhase,
    },
    store::file::{
        GraphMeta,
        now,
    },
    types::{
        Input,
        InputRecord,
        ReadInputReport,
        Split,
        StepInfo,
        StepKind,
    },
};

/// One reader input after resolving sources and splitting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Item {
    pub label: String,
    pub text: String,
}

/// Resolve every input to text (files checked against `allow_fs`) and split
/// it, before anything is read: an invalid input changes nothing.
pub(crate) fn resolve_inputs(
    inputs: Vec<Input>,
    split: Split,
    allow_fs: Option<&Path>,
) -> Result<Vec<Item>, ApiError> {
    let mut items = Vec::new();
    for input in inputs {
        let (label, text) = match input {
            Input::Text { text, label } => (label.unwrap_or_else(|| "<text>".into()), text),
            Input::File { path } => {
                let full = check_file(&path, allow_fs)?;
                let bytes = fs::read(&full)?;
                let text = String::from_utf8(bytes).map_err(|_| {
                    ApiError::InvalidInput(format!("'{path}' is not valid UTF-8"))
                })?;
                (path, text)
            },
        };
        split_into(&label, &text, split, &mut items);
    }
    Ok(items)
}

fn check_file(
    path: &str,
    allow_fs: Option<&Path>,
) -> Result<PathBuf, ApiError> {
    let Some(root) = allow_fs else {
        return Err(ApiError::FileAccess(format!(
            "file inputs are disabled; '{path}' was not read"
        )));
    };
    let root = root.canonicalize()?;
    let full = Path::new(path)
        .canonicalize()
        .map_err(|e| ApiError::InvalidInput(format!("cannot read '{path}': {e}")))?;
    if !full.starts_with(&root) {
        return Err(ApiError::FileAccess(format!(
            "'{path}' is outside the allowed directory {}",
            root.display()
        )));
    }
    Ok(full)
}

/// Split a source; empty items are kept only for `Split::None` (reported as
/// skipped by the reader).
fn split_into(
    label: &str,
    text: &str,
    split: Split,
    items: &mut Vec<Item>,
) {
    split_each(label, text, split, |label, text| {
        items.push(Item {
            label,
            text: text.to_string(),
        })
    });
}

/// Call `f` with the label and text of every item `source` splits into, in
/// reader order (shared by [`resolve_inputs`] and `progress::plan_read`).
pub(crate) fn split_each(
    label: &str,
    text: &str,
    split: Split,
    mut f: impl FnMut(String, &str),
) {
    match split {
        Split::None => f(label.to_string(), text),
        Split::Lines => text
            .lines()
            .enumerate()
            .filter(|(_, line)| !line.trim().is_empty())
            .for_each(|(n, line)| f(format!("{label}:{}", n + 1), line)),
        Split::Paragraphs => {
            let mut start: Option<usize> = None;
            let mut lines: Vec<&str> = Vec::new();
            for (n, line) in text.lines().chain(std::iter::once("")).enumerate() {
                if line.trim().is_empty() {
                    if let Some(first) = start.take() {
                        f(format!("{label}:{}", first + 1), &lines.join("\n"));
                        lines.clear();
                    }
                } else {
                    start.get_or_insert(n);
                    lines.push(line);
                }
            }
        },
    }
}

/// Minimum time between two progress events of one input (besides its
/// start and end).
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// Emits throttled progress events of a request: one at the start of every
/// non-empty input, then when chars advanced and [`PROGRESS_INTERVAL`]
/// passed, and always at the input's end.
struct Emitter<'a> {
    emit: Option<&'a dyn Fn(Event)>,
    graph: &'a str,
    request: Option<u64>,
    /// Items of the request.
    inputs: usize,
    request_total: usize,
    /// Chars of the finished items.
    done: usize,
    input: usize,
    label: String,
    total: usize,
    /// Chars and time of the last event of the current input.
    last: Option<(usize, Instant)>,
}

impl<'a> Emitter<'a> {
    fn new(
        emit: Option<&'a dyn Fn(Event)>,
        graph: &'a str,
        request: Option<u64>,
        inputs: usize,
        request_total: usize,
    ) -> Self {
        Self {
            emit,
            graph,
            request,
            inputs,
            request_total,
            done: 0,
            input: 0,
            label: String::new(),
            total: 0,
            last: None,
        }
    }

    /// Start input `input` of `total` chars (emits its start event).
    fn begin(
        &mut self,
        input: usize,
        label: &str,
        total: usize,
        now: Instant,
    ) {
        self.input = input;
        self.label = label.to_string();
        self.total = total;
        self.last = None;
        self.step(0, now);
    }

    fn step(
        &mut self,
        chars: usize,
        now: Instant,
    ) {
        let Some(emit) = self.emit else { return };
        let due = match self.last {
            None => true,
            Some((last_chars, last_time)) =>
                (chars == self.total && last_chars != chars)
                    || (chars > last_chars
                        && now.duration_since(last_time) >= PROGRESS_INTERVAL),
        };
        if !due {
            return;
        }
        self.last = Some((chars, now));
        emit(Event::ReadProgress {
            graph: self.graph.to_string(),
            request: self.request,
            input: self.input,
            chars,
            total: self.total,
            phase: Some(ReadPhase::Reading),
            label: Some(self.label.clone()),
            inputs: Some(self.inputs),
            request_chars: Some(self.done + chars),
            request_total: Some(self.request_total),
        });
    }

    /// The current input is read completely.
    fn finish(&mut self) {
        self.done += self.total;
    }
}

/// The event announcing that `items` were read and the graph is saved now.
pub(crate) fn saving_event(
    graph: &str,
    request: Option<u64>,
    items: &[Item],
) -> Event {
    let request_total = items.iter().map(|item| item.text.chars().count()).sum();
    let last = items.last();
    let total = last.map_or(0, |item| item.text.chars().count());
    Event::ReadProgress {
        graph: graph.to_string(),
        request,
        input: items.len().saturating_sub(1),
        chars: total,
        total,
        phase: Some(ReadPhase::Saving),
        label: last.map(|item| item.label.clone()),
        inputs: Some(items.len()),
        request_chars: Some(request_total),
        request_total: Some(request_total),
    }
}

fn step_info(step: &Step) -> StepInfo {
    StepInfo {
        kind: match step.kind {
            ReadStepKind::Unknown => StepKind::Unknown,
            ReadStepKind::Forward(width) => StepKind::Forward { width },
            ReadStepKind::Expansion { postfix, expansion } =>
                StepKind::Expansion { postfix, expansion },
        },
        root_width: step.root,
        dissolved: step.dissolved,
        discarded: step.discarded,
        stabilized: step.stabilized,
    }
}

pub(crate) struct ReadOutcome {
    pub inputs: Vec<ReadInputReport>,
    pub skipped: Vec<String>,
}

/// Read `items` into `graph`, appending to the input log in `meta`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn read_items(
    graph: &PositionedGraphRef,
    meta: &mut GraphMeta,
    items: Vec<Item>,
    steps: bool,
    graph_name: &str,
    request: Option<u64>,
    emit: Option<&dyn Fn(Event)>,
) -> ReadOutcome {
    let mut inputs = Vec::new();
    let mut skipped = Vec::new();
    let totals: Vec<usize> = items.iter().map(|item| item.text.chars().count()).collect();
    let mut progress = Emitter::new(
        emit,
        graph_name,
        request,
        items.len(),
        totals.iter().sum(),
    );
    for ((input, Item { label, text }), total) in items.into_iter().enumerate().zip(totals) {
        if total == 0 {
            skipped.push(label);
            continue;
        }
        progress.begin(input, &label, total, Instant::now());
        let mut recorded = Vec::new();
        let token = context_read::read_observed(graph, text.chars(), |step| {
            progress.step(step.root, Instant::now());
            if steps {
                recorded.push(step_info(step));
            }
        })
        .expect("a non-empty input reads to a token");
        // The reader's last step covers the input; make sure its end is reported.
        progress.step(total, Instant::now());
        progress.finish();
        let id = meta.inputs.len() as u32;
        meta.inputs.push(InputRecord {
            id,
            label: label.clone(),
            token: token.index.0,
            width: token.width.0,
            read_at: now(),
        });
        let guard = graph.read();
        inputs.push(ReadInputReport {
            id,
            label,
            token: text::token_info(&guard, token.index, text::DEFAULT_LABEL_WIDTH),
            chars: total,
            steps: steps.then_some(recorded),
        });
    }
    ReadOutcome { inputs, skipped }
}

/// A detached copy for dry runs.
pub(crate) fn copy(graph: &PositionedGraphRef) -> PositionedGraphRef {
    PositionedGraphRef::new(PositionedGraph::clone(&graph.read()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels_and_texts(items: &[Item]) -> Vec<(&str, &str)> {
        items.iter().map(|i| (i.label.as_str(), i.text.as_str())).collect()
    }

    #[test]
    fn splitting() {
        let text = "one\n\n  \ntwo\nthree\n\n\nfour";
        let mut items = Vec::new();
        split_into("f", text, Split::Lines, &mut items);
        assert_eq!(
            labels_and_texts(&items),
            [("f:1", "one"), ("f:4", "two"), ("f:5", "three"), ("f:8", "four")]
        );
        items.clear();
        split_into("f", text, Split::Paragraphs, &mut items);
        assert_eq!(
            labels_and_texts(&items),
            [("f:1", "one"), ("f:4", "two\nthree"), ("f:8", "four")]
        );
        items.clear();
        split_into("f", "", Split::None, &mut items);
        assert_eq!(labels_and_texts(&items), [("f", "")]);
    }

    /// `(input, chars, request_chars, label)` of the emitted events.
    fn emitted(
        run: impl FnOnce(&mut Emitter<'_>, Instant),
    ) -> Vec<(usize, usize, usize, String)> {
        let events = std::cell::RefCell::new(Vec::new());
        let record = |event: Event| events.borrow_mut().push(event);
        let mut emitter = Emitter::new(Some(&record), "g", Some(3), 3, 25);
        run(&mut emitter, Instant::now());
        events
            .into_inner()
            .into_iter()
            .map(|event| match event {
                Event::ReadProgress {
                    graph,
                    request,
                    input,
                    chars,
                    phase,
                    label,
                    inputs,
                    request_chars,
                    request_total,
                    ..
                } => {
                    assert_eq!(
                        (graph.as_str(), request, phase, inputs, request_total),
                        ("g", Some(3), Some(ReadPhase::Reading), Some(3), Some(25))
                    );
                    (input, chars, request_chars.unwrap(), label.unwrap())
                },
                other => panic!("{other:?}"),
            })
            .collect()
    }

    #[test]
    fn progress_is_throttled() {
        let ms = Duration::from_millis;
        let events = emitted(|emitter, t| {
            emitter.begin(0, "a", 10, t);
            emitter.step(2, t + ms(50));
            emitter.step(3, t + ms(100));
            emitter.step(5, t + ms(199));
            emitter.step(6, t + ms(200));
            emitter.step(6, t + ms(400));
            emitter.step(10, t + ms(401));
            emitter.step(10, t + ms(600));
            emitter.finish();
            // input 1 is empty and skipped by the reader
            emitter.begin(2, "c", 15, t + ms(600));
            emitter.step(15, t + ms(601));
            emitter.finish();
        });
        assert_eq!(
            events,
            [
                (0, 0, 0, "a".into()),
                (0, 3, 3, "a".into()),
                (0, 6, 6, "a".into()),
                (0, 10, 10, "a".into()),
                (2, 0, 10, "c".into()),
                (2, 15, 25, "c".into()),
            ]
        );
    }

    #[test]
    fn progress_counts_chars() {
        let graph = PositionedGraphRef::default();
        let mut meta = GraphMeta::new("g");
        let events = std::cell::RefCell::new(Vec::new());
        let record = |event: Event| events.borrow_mut().push(event);
        let items = vec![
            Item { label: "u".into(), text: "äöü€ä".into() },
            Item { label: "e".into(), text: String::new() },
            Item { label: "v".into(), text: "ğx".into() },
        ];
        let outcome = read_items(&graph, &mut meta, items, false, "g", None, Some(&record));
        assert_eq!(outcome.skipped, ["e"]);
        let events = events.into_inner();
        let last = |input: usize| {
            events
                .iter()
                .rev()
                .find_map(|event| match event {
                    Event::ReadProgress { input: i, chars, total, request_chars, request_total, .. }
                        if *i == input =>
                        Some((*chars, *total, *request_chars, *request_total)),
                    _ => None,
                })
                .unwrap()
        };
        assert_eq!(last(0), (5, 5, Some(5), Some(7)));
        assert_eq!(last(2), (2, 2, Some(7), Some(7)));
        assert!(!events.iter().any(|event| matches!(event, Event::ReadProgress { input: 1, .. })));
        assert!(matches!(events[0], Event::ReadProgress { input: 0, chars: 0, .. }));
    }

    #[test]
    fn file_access() {
        let dir = tempfile::tempdir().unwrap();
        let inside = dir.path().join("a.txt");
        fs::write(&inside, "abc").unwrap();
        let file = |path: &Path| vec![Input::File { path: path.display().to_string() }];
        assert!(matches!(
            resolve_inputs(file(&inside), Split::None, None),
            Err(ApiError::FileAccess(_))
        ));
        let items = resolve_inputs(file(&inside), Split::None, Some(dir.path())).unwrap();
        assert_eq!(items[0].text, "abc");
        let other = tempfile::tempdir().unwrap();
        let outside = other.path().join("b.txt");
        fs::write(&outside, "x").unwrap();
        assert!(matches!(
            resolve_inputs(file(&outside), Split::None, Some(dir.path())),
            Err(ApiError::FileAccess(_))
        ));
        let binary = dir.path().join("bin");
        fs::write(&binary, [0xff, 0xfe]).unwrap();
        assert!(matches!(
            resolve_inputs(file(&binary), Split::None, Some(dir.path())),
            Err(ApiError::InvalidInput(_))
        ));
    }
}
