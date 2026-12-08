//! Read progress for displays: request ids, the plan of a read, and a
//! tracker folding [`Event::ReadProgress`] events into an overall state
//! with an estimate of the remaining time. Pure code without I/O, shared by
//! the CLI and the MCP server.

mod estimate;
mod text;
mod tracker;
#[cfg(test)]
mod tests;

pub use text::{
    holder_text,
    wait_text,
};

use std::{
    collections::VecDeque,
    sync::{
        OnceLock,
        atomic::{
            AtomicU64,
            Ordering,
        },
    },
    time::{
        Duration,
        Instant,
    },
};

use crate::{
    types::{
        Input,
        Split,
    },
    util::split::split_each,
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

/// One reader input of a planned read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedInput {
    pub label: String,
    /// Chars (Unicode scalar values) of the input.
    pub chars: usize,
}

/// The items a read will process, in the order (and with the indexes) of
/// its progress events.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReadPlan {
    pub inputs: Vec<PlannedInput>,
}

impl ReadPlan {
    pub fn total_chars(&self) -> usize {
        self.inputs.iter().map(|input| input.chars).sum()
    }

    pub fn len(&self) -> usize {
        self.inputs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.inputs.is_empty()
    }

    /// Chars of the items before `index`.
    fn chars_before(
        &self,
        index: usize,
    ) -> usize {
        self.inputs.iter().take(index).map(|input| input.chars).sum()
    }
}

/// The items a session will read from `inputs` after splitting, including
/// empty items (0 chars, skipped by the reader); `None` if an input is a
/// file (read by the executing process).
pub fn plan_read(
    inputs: &[Input],
    split: Split,
) -> Option<ReadPlan> {
    let mut plan = ReadPlan::default();
    for input in inputs {
        let Input::Text { text, label } = input else {
            return None;
        };
        let label = label.as_deref().unwrap_or("<text>");
        split_each(label, text, split, |label, text| {
            plan.inputs.push(PlannedInput {
                label,
                chars: text.chars().count(),
            })
        });
    }
    Some(plan)
}

/// Phase of a tracked read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgressPhase {
    Reading,
    /// All chars are read and no save was announced (manual save, a
    /// finished batch group).
    Finishing,
    /// The graph is being saved.
    Saving,
}

/// Estimate of the remaining time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Eta {
    /// Too early or too little progress for an estimate.
    Estimating,
    Remaining(Duration),
    /// No progress for [`STALL_AFTER`].
    Stalled,
}

/// The state of a read at one moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgressSnapshot {
    pub phase: ProgressPhase,
    /// 0-based index of the current item within the whole read.
    pub input: Option<usize>,
    pub inputs: usize,
    pub label: Option<String>,
    /// Chars read.
    pub done: usize,
    /// Chars of the whole read.
    pub total: usize,
    pub elapsed: Duration,
    pub eta: Eta,
}

impl ProgressSnapshot {
    /// Percentage read, rounded down; 100 only when everything is read.
    pub fn percent(&self) -> u8 {
        if self.total == 0 {
            return if self.phase == ProgressPhase::Reading { 0 } else { 100 };
        }
        if self.done >= self.total {
            return 100;
        }
        (self.done as u128 * 100 / self.total as u128) as u8
    }
}

/// Length of the sliding window the rate is measured in.
pub const ETA_WINDOW: Duration = Duration::from_secs(10);
/// No estimate before this much time has passed.
pub const ETA_MIN_ELAPSED: Duration = Duration::from_secs(2);
/// [`Eta::Stalled`] after this long without progress.
pub const STALL_AFTER: Duration = Duration::from_secs(10);
/// Upper bound of kept samples (events come at most every 100 ms per input).
const MAX_SAMPLES: usize = 4096;
/// The first chars of an input whose cost estimates later planned inputs.
const INPUT_START_CHARS: usize = 2000;
/// A shown estimate is replaced when it is this old ...
pub const ETA_ANCHOR_AGE: Duration = Duration::from_secs(5);
/// ... or when a new estimate differs from it by more than this share.
pub const ETA_ANCHOR_TOLERANCE: f64 = 0.15;
/// Chars of an input before its cost exponent is fitted (reader scaling
/// plan E3); checkpoints are taken at log-spaced positions from here.
const FIT_MIN_CHARS: usize = 2000;
/// Ratio of successive checkpoint positions (√2).
const CHECKPOINT_RATIO: f64 = std::f64::consts::SQRT_2;
/// The fit uses the checkpoints within this factor below the latest one.
const FIT_SPAN: f64 = 4.0;
/// Bounds of the fitted cost exponent: the reader is at least linear.
const EXPONENT_BOUNDS: (f64, f64) = (1.0, 3.5);
/// The fit extrapolates an input to at most this multiple of its read
/// part (from 20% of the input); before, the rate estimates it. An early
/// exponent of spiky costs is too uncertain for a far extrapolation.
const FIT_MAX_EXTRAPOLATION: f64 = 5.0;

/// Folds progress events of one read into a [`ProgressSnapshot`].
///
/// Events are not filtered by request id: the caller feeds only events of
/// its own request (observed sinks are trusted). `done` never decreases.
#[derive(Debug, Clone)]
pub struct ProgressTracker {
    start: Instant,
    plan: Option<ReadPlan>,
    /// Items and chars of the read as learned from events.
    event_inputs: usize,
    event_total: usize,
    done: usize,
    input: Option<usize>,
    label: Option<String>,
    /// Item offset of the latest `Saving` event, until a later reading
    /// event at a higher offset.
    saving: Option<usize>,
    /// `(time, done)` of every update within [`ETA_WINDOW`], plus one
    /// older anchor.
    samples: VecDeque<(Instant, usize)>,
    /// When `done` last increased.
    last_progress: Option<Instant>,
    /// Like `samples`, but only of the current input, starting with its
    /// start (time, done) as the anchor.
    input_samples: VecDeque<(Instant, usize)>,
    /// Time and done at the start of the current input.
    input_start: Option<(Instant, usize)>,
    /// Whether the start cost of the current input is in `start_cost`.
    start_recorded: bool,
    /// Chars and seconds of the observed starts (first
    /// [`INPUT_START_CHARS`]) of inputs.
    start_cost: (usize, f64),
    /// The rate of the previous input at its end.
    previous_rate: Option<f64>,
    /// The shown estimate: `(time, remaining)`, counted down from `time`.
    shown: Option<(Instant, Duration)>,
    /// `(seconds, chars)` since the start of the current input at
    /// log-spaced positions ([`CHECKPOINT_RATIO`]) for the cost exponent.
    checkpoints: Vec<(f64, usize)>,
}
