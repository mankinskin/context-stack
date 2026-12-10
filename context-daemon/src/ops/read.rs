//! Read inputs into a graph (the only mutation).

use std::{
    sync::{
        Arc,
        mpsc,
    },
    thread,
    time::{
        Duration,
        Instant,
    },
};

use context_read::{
    ReadStep,
    Reader,
    Step,
    StepKind as ReadStepKind,
};
use context_telemetry::{
    Interest,
    Signal,
    SinkLayer,
    attach,
    from_fn,
};
use context_trace::{
    Token,
    positioned::PositionedGraphRef,
};
use tracing::{
    Dispatch,
    dispatcher,
};
use tracing_subscriber::layer::SubscriberExt;

use context_render::text;
use context_api::{
    input::Sequence,
    types::{
        InputRecord,
        ReadInputReport,
        StepInfo,
        StepKind,
    },
};

use crate::store::file::GraphMeta;
use context_format::native::now;

/// Reader progress, independent of the transport's event format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReadSignal {
    Created,
    Items { items: Vec<(String, usize)> },
    Item { index: usize },
    Chars { done: usize },
    Saving,
}

pub(crate) type SignalSink = std::sync::Arc<dyn Fn(&ReadSignal) + Send + Sync>;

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

/// Stack of the reading thread, as large as the command thread's.
const READ_STACK_SIZE: usize = 256 << 20;

/// Read `text`, passing every committed step to `observe` as it happens.
///
/// Temporary until the request span carries the progress sink: the sink must
/// be `'static`, so it forwards the steps from the thread that reads to this
/// one. Without a sink layer on the current dispatcher the read runs under a
/// private one.
fn read_with_steps(
    graph: &PositionedGraphRef,
    text: &str,
    mut observe: impl FnMut(&ReadStep),
) -> Option<Token> {
    enum Message {
        Step(ReadStep),
        Done,
    }
    let current = dispatcher::get_default(Dispatch::clone);
    let (sender, receiver) = mpsc::channel();
    thread::scope(|scope| {
        let reader = thread::Builder::new()
            .name("context-read".into())
            .stack_size(READ_STACK_SIZE)
            .spawn_scoped(scope, || {
                // Owned here, so a panicking read disconnects the channel and
                // `join` re-raises the panic.
                let sender = sender;
                let steps = sender.clone();
                let sink = Arc::new(from_fn(move |record| {
                    if let Some(step) = ReadStep::decode(record) {
                        let _ = steps.send(Message::Step(step));
                    }
                }));
                let private = std::iter::once_with(|| {
                    Dispatch::new(tracing_subscriber::registry().with(SinkLayer::new()))
                });
                let token = std::iter::once(current)
                    .chain(private)
                    .find_map(|dispatch| {
                        dispatcher::with_default(&dispatch, || {
                            let span = tracing::debug_span!("read_items");
                            attach(&span, Interest::signal::<ReadStep>(), sink.clone()).ok()?;
                            Some(span.in_scope(|| Reader::new(graph).read(text)))
                        })
                    })
                    .expect("a private dispatcher accepts sinks");
                let _ = sender.send(Message::Done);
                token
            })
            .expect("spawning the reading thread");
        while let Ok(Message::Step(step)) = receiver.recv() {
            observe(&step);
        }
        reader.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

pub(crate) struct ReadOutcome {
    pub inputs: Vec<ReadInputReport>,
    pub skipped: Vec<String>,
}

/// Read `sequences` into `graph`, appending to the input log in `meta`.
pub(crate) fn read_items(
    graph: &PositionedGraphRef,
    meta: &mut GraphMeta,
    sequences: Vec<Sequence>,
    steps: bool,
    emit: &mut dyn FnMut(ReadSignal),
) -> ReadOutcome {
    let mut inputs = Vec::new();
    let mut skipped = Vec::new();
    let totals: Vec<usize> = sequences.iter().map(|item| item.text.chars().count()).collect();
    emit(ReadSignal::Items {
        items: sequences.iter().zip(&totals).map(|(item, &total)| (item.label.clone(), total)).collect(),
    });
    let mut progress = Emitter::new(emit);
    for ((input, Sequence { label, text }), total) in sequences.into_iter().enumerate().zip(totals) {
        if total == 0 {
            skipped.push(label);
            continue;
        }
        progress.begin(input, total, Instant::now());
        let mut recorded = Vec::new();
        let token = read_with_steps(graph, &text, |step| {
            progress.step(step.root, Instant::now());
            if steps {
                recorded.push(step_info(&step.step()));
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
        let sequences = [("u", "äöü€ä"), ("e", ""), ("v", "ğx")]
            .map(|(label, text)| Sequence { label: label.into(), text: text.into() })
            .to_vec();
        let outcome = read_items(&graph, &mut meta, sequences, false, &mut |signal| signals.push(signal));
        assert_eq!(outcome.skipped, ["e"]);
        assert_eq!(signals[0], ReadSignal::Items { items: vec![("u".into(), 5), ("e".into(), 0), ("v".into(), 2)] });
        assert_eq!(signals[1], ReadSignal::Item { index: 0 });
        let next = signals.iter().position(|s| *s == ReadSignal::Item { index: 2 }).unwrap();
        assert_eq!(signals[next - 1], ReadSignal::Chars { done: 5 });
        assert_eq!(signals.last(), Some(&ReadSignal::Chars { done: 7 }));
        assert!(!signals.contains(&ReadSignal::Item { index: 1 }));
    }
}
