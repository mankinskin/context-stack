//! Read inputs into a graph (the only mutation).

use std::{
    fs,
    io::{
        ErrorKind,
        Read,
    },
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
use context_trace::positioned::PositionedGraphRef;

use super::text;
use context_api::{
    error::ApiError,
    types::{
        Input,
        InputRecord,
        ReadInputReport,
        Split,
        StepInfo,
        StepKind,
    },
    util::split::split_each,
};

use crate::store::file::{
    GraphMeta,
    now,
};

mod resolution;
use resolution::ResolutionProgress;
#[cfg(test)]
mod resolution_tests;

/// One reader input after resolving sources and splitting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Item {
    pub label: String,
    pub text: String,
}

/// Reader progress, independent of the transport's event format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReadSignal {
    Resolving,
    ResolutionProgress {
        input: usize,
        completed: u64,
        size: u64,
        copied: u64,
    },
    Resolved { bytes: u64 },
    Created,
    Items { items: Vec<(String, usize)> },
    Item { index: usize },
    Chars { done: usize },
    Saving,
}

pub(crate) type SignalSink = std::sync::Arc<dyn Fn(&ReadSignal) + Send + Sync>;

/// Resolve every input to text (files checked against `allow_fs`) and split
/// it, before anything is read: an invalid input changes nothing.
#[cfg(test)]
pub(crate) fn resolve_inputs(
    inputs: Vec<Input>,
    split: Split,
    allow_fs: Option<&Path>,
) -> Result<Vec<Item>, ApiError> {
    resolve_inputs_counted(inputs, split, allow_fs, None).map(|(items, _)| items)
}

pub(crate) fn resolve_inputs_counted(
    inputs: Vec<Input>,
    split: Split,
    allow_fs: Option<&Path>,
    signals: Option<&SignalSink>,
) -> Result<(Vec<Item>, u64), ApiError> {
    resolve_inputs_with_interval(inputs, split, allow_fs, signals, PROGRESS_INTERVAL)
}

fn resolve_inputs_with_interval(
    inputs: Vec<Input>,
    split: Split,
    allow_fs: Option<&Path>,
    signals: Option<&SignalSink>,
    interval: Duration,
) -> Result<(Vec<Item>, u64), ApiError> {
    let mut items = Vec::new();
    let mut bytes = 0u64;
    let mut progress = signals.map(|sink| ResolutionProgress::new(sink, interval));
    for (index, input) in inputs.into_iter().enumerate() {
        let (label, text) = match input {
            Input::Text { text, label } => {
                if let Some(progress) = &mut progress {
                    progress.source(index, bytes, text.len() as u64, false);
                }
                (label.unwrap_or_else(|| "<text>".into()), text)
            },
            Input::File { path } => {
                let full = check_file(&path, allow_fs)?;
                let contents = if let Some(progress) = &mut progress {
                    let mut file = fs::File::open(&full)?;
                    progress.source(
                        index,
                        bytes,
                        file.metadata()?.len(),
                        true,
                    );
                    let mut contents = Vec::new();
                    let mut chunk = [0u8; 64 * 1024];
                    loop {
                        match file.read(&mut chunk) {
                            Ok(0) => break,
                            Ok(n) => {
                                contents.extend_from_slice(&chunk[..n]);
                                progress.file_read(contents.len() as u64, false);
                            }
                            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                            Err(error) => return Err(error.into()),
                        }
                    }
                    progress.file_read(contents.len() as u64, true);
                    contents
                } else {
                    fs::read(&full)?
                };
                let text = String::from_utf8(contents).map_err(|_| {
                    ApiError::InvalidInput(format!("'{path}' is not valid UTF-8"))
                })?;
                (path, text)
            },
        };
        split_into(&label, &text, split, &mut items, progress.as_mut());
        bytes = bytes.saturating_add(text.len() as u64);
        if let Some(progress) = &mut progress {
            progress.finish_source();
        }
    }
    Ok((items, bytes))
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

pub(crate) fn file_input_size(
    path: &str,
    allow_fs: Option<&Path>,
) -> Result<u64, ApiError> {
    Ok(fs::metadata(check_file(path, allow_fs)?)?.len())
}

/// Split a source; empty items are kept only for `Split::None` (reported as
/// skipped by the reader).
fn split_into(
    label: &str,
    text: &str,
    split: Split,
    items: &mut Vec<Item>,
    mut progress: Option<&mut ResolutionProgress<'_>>,
) {
    split_each(label, text, split, |label, text| {
        let text = if let Some(progress) = &mut progress {
            progress.copy(text)
        } else {
            text.to_string()
        };
        items.push(Item {
            label,
            text,
        })
    });
}

/// Minimum time between two progress events of one input (besides its
/// start and end).
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// Emits throttled progress signals of a request: one at the start of every
/// non-empty input, then when chars advanced and [`PROGRESS_INTERVAL`]
/// passed, and always at the input's end.
struct Emitter<'a> {
    emit: &'a mut dyn FnMut(ReadSignal),
    /// Chars of the finished items.
    done: usize,
    total: usize,
    /// Chars and time of the last event of the current input.
    last: Option<(usize, Instant)>,
}

impl<'a> Emitter<'a> {
    fn new(
        emit: &'a mut dyn FnMut(ReadSignal),
    ) -> Self {
        Self {
            emit,
            done: 0,
            total: 0,
            last: None,
        }
    }

    /// Start input `input` of `total` chars (emits its start event).
    fn begin(
        &mut self,
        input: usize,
        total: usize,
        now: Instant,
    ) {
        self.total = total;
        self.last = Some((0, now));
        (self.emit)(ReadSignal::Item { index: input });
    }

    fn step(
        &mut self,
        chars: usize,
        now: Instant,
    ) {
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
        (self.emit)(ReadSignal::Chars { done: self.done + chars });
    }

    /// The current input is read completely.
    fn finish(&mut self) {
        self.done += self.total;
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
pub(crate) fn read_items(
    graph: &PositionedGraphRef,
    meta: &mut GraphMeta,
    items: Vec<Item>,
    steps: bool,
    emit: &mut dyn FnMut(ReadSignal),
) -> ReadOutcome {
    let mut inputs = Vec::new();
    let mut skipped = Vec::new();
    let totals: Vec<usize> = items.iter().map(|item| item.text.chars().count()).collect();
    emit(ReadSignal::Items {
        items: items.iter().zip(&totals).map(|(item, &total)| (item.label.clone(), total)).collect(),
    });
    let mut progress = Emitter::new(emit);
    for ((input, Item { label, text }), total) in items.into_iter().enumerate().zip(totals) {
        if total == 0 {
            skipped.push(label);
            continue;
        }
        progress.begin(input, total, Instant::now());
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
            vertex: None,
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
        split_into("f", text, Split::Lines, &mut items, None);
        assert_eq!(
            labels_and_texts(&items),
            [("f:1", "one"), ("f:4", "two"), ("f:5", "three"), ("f:8", "four")]
        );
        items.clear();
        split_into("f", text, Split::Paragraphs, &mut items, None);
        assert_eq!(
            labels_and_texts(&items),
            [("f:1", "one"), ("f:4", "two\nthree"), ("f:8", "four")]
        );
        items.clear();
        split_into("f", "", Split::None, &mut items, None);
        assert_eq!(labels_and_texts(&items), [("f", "")]);
    }

    #[test]
    fn progress_is_throttled() {
        let ms = Duration::from_millis;
        let mut signals = Vec::new();
        {
            let mut record = |signal| signals.push(signal);
            let mut emitter = Emitter::new(&mut record);
            let t = Instant::now();
            emitter.begin(0, 10, t);
            emitter.step(2, t + ms(50));
            emitter.step(3, t + ms(100));
            emitter.step(5, t + ms(199));
            emitter.step(6, t + ms(200));
            emitter.step(6, t + ms(400));
            emitter.step(10, t + ms(401));
            emitter.step(10, t + ms(600));
            emitter.finish();
            // input 1 is empty and skipped by the reader
            emitter.begin(2, 15, t + ms(600));
            emitter.step(15, t + ms(601));
            emitter.finish();
        }
        assert_eq!(
            signals,
            [
                ReadSignal::Item { index: 0 },
                ReadSignal::Chars { done: 3 },
                ReadSignal::Chars { done: 6 },
                ReadSignal::Chars { done: 10 },
                ReadSignal::Item { index: 2 },
                ReadSignal::Chars { done: 25 },
            ]
        );
    }

    #[test]
    fn progress_counts_chars() {
        let graph = PositionedGraphRef::default();
        let mut meta = GraphMeta::new("g");
        let mut signals = Vec::new();
        let items = resolve_inputs(vec![
            Input::Text { label: Some("u".into()), text: "äöü€ä".into() },
            Input::Text { label: Some("e".into()), text: String::new() },
            Input::Text { label: Some("v".into()), text: "ğx".into() },
        ], Split::None, None).unwrap();
        let outcome = read_items(&graph, &mut meta, items, false, &mut |signal| signals.push(signal));
        assert_eq!(outcome.skipped, ["e"]);
        assert_eq!(signals[0], ReadSignal::Items { items: vec![("u".into(), 5), ("e".into(), 0), ("v".into(), 2)] });
        assert_eq!(signals[1], ReadSignal::Item { index: 0 });
        let next = signals.iter().position(|s| *s == ReadSignal::Item { index: 2 }).unwrap();
        assert_eq!(signals[next - 1], ReadSignal::Chars { done: 5 });
        assert_eq!(signals.last(), Some(&ReadSignal::Chars { done: 7 }));
        assert!(!signals.contains(&ReadSignal::Item { index: 1 }));
    }

    #[test]
    fn signals_report_actual_split_items() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("input");
        fs::write(&path, "ä\n\nxy\n").unwrap();
        for (split, expected) in [
            (Split::Lines, vec![(format!("{}:1", path.display()), 1), (format!("{}:3", path.display()), 2)]),
            (Split::Paragraphs, vec![(format!("{}:1", path.display()), 1), (format!("{}:3", path.display()), 2)]),
        ] {
            let items = resolve_inputs(
                vec![Input::File { path: path.display().to_string() }],
                split,
                Some(dir.path()),
            ).unwrap();
            let mut signals = Vec::new();
            read_items(&PositionedGraphRef::default(), &mut GraphMeta::new("g"), items, false, &mut |s| signals.push(s));
            assert_eq!(signals[0], ReadSignal::Items { items: expected });
        }
        let items = resolve_inputs(vec![Input::Text { label: None, text: "\n\n".into() }], Split::Lines, None).unwrap();
        let mut signals = Vec::new();
        read_items(&PositionedGraphRef::default(), &mut GraphMeta::new("g"), items, false, &mut |s| signals.push(s));
        assert_eq!(signals, [ReadSignal::Items { items: vec![] }]);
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
