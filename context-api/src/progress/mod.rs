//! Read progress for displays: request ids, the plan of a read, and a
//! tracker folding [`Event::ReadProgress`] events into an overall state
//! with an estimate of the remaining time. Pure code without I/O, shared by
//! the CLI and the MCP server.

mod text;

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
    event::{
        Event,
        ReadPhase,
    },
    ops::read::split_each,
    types::{
        Input,
        Split,
    },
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

impl ProgressTracker {
    pub fn new(start: Instant) -> Self {
        Self {
            start,
            plan: None,
            event_inputs: 0,
            event_total: 0,
            done: 0,
            input: None,
            label: None,
            saving: None,
            samples: VecDeque::new(),
            last_progress: None,
            input_samples: VecDeque::new(),
            input_start: None,
            start_recorded: false,
            start_cost: (0, 0.0),
            previous_rate: None,
            shown: None,
            checkpoints: Vec::new(),
        }
    }

    /// Take items, labels and the total from `plan` instead of the events.
    pub fn with_plan(
        mut self,
        plan: ReadPlan,
    ) -> Self {
        self.plan = Some(plan);
        self
    }

    /// Fold in an event of the request; other events are ignored.
    pub fn update(
        &mut self,
        event: &Event,
        now: Instant,
    ) {
        self.update_offset(event, 0, 0, now);
    }

    /// [`Self::update`] for an event of a part of the read (a batch group)
    /// that starts at item `item_offset` and char `char_offset` of the
    /// whole read.
    pub fn update_offset(
        &mut self,
        event: &Event,
        item_offset: usize,
        char_offset: usize,
        now: Instant,
    ) {
        let Event::ReadProgress {
            input,
            chars,
            total,
            phase,
            label,
            inputs,
            request_chars,
            request_total,
            ..
        } = event
        else {
            return;
        };
        let index = item_offset + input;
        // Old events carry only the counts of their input: place it by the
        // plan if there is one, else after the group's offset.
        let input_offset = match &self.plan {
            Some(plan) => plan.chars_before(index),
            None => char_offset,
        };
        let done = request_chars.map_or(input_offset + chars, |chars| char_offset + chars);
        let event_total = request_total.map_or(input_offset + total, |total| char_offset + total);
        self.event_total = self.event_total.max(event_total);
        self.event_inputs = self
            .event_inputs
            .max(item_offset + inputs.unwrap_or(input + 1));
        if self.input.is_none_or(|current| index >= current) {
            let same = self.input == Some(index);
            let label = label.clone().or_else(|| self.plan_label(index));
            if label.is_some() || !same {
                self.label = label;
            }
            if !same {
                let start = request_chars.map_or(input_offset, |request_chars| {
                    (char_offset + request_chars).saturating_sub(*chars)
                });
                self.begin_input(start, done, now);
            }
            self.input = Some(index);
        }
        match phase {
            Some(ReadPhase::Saving) => self.saving = Some(item_offset),
            _ =>
                if self.saving.is_some_and(|saving| item_offset > saving) {
                    self.saving = None;
                },
        }
        self.advance(done, now);
    }

    /// After a successful response: `done_items` items with `done_chars`
    /// chars of the read are complete (covers events lost in transit).
    pub fn reconcile(
        &mut self,
        done_items: usize,
        done_chars: usize,
        now: Instant,
    ) {
        self.event_total = self.event_total.max(done_chars);
        self.event_inputs = self.event_inputs.max(done_items);
        if let Some(last) = done_items.checked_sub(1)
            && self.input.is_none_or(|current| last > current)
        {
            let start = self.plan.as_ref().map_or(done_chars, |plan| plan.chars_before(last));
            self.begin_input(start, done_chars, now);
            self.input = Some(last);
            self.label = self.plan_label(last);
        }
        self.advance(done_chars, now);
    }

    fn plan_label(
        &self,
        index: usize,
    ) -> Option<String> {
        self.plan
            .as_ref()
            .and_then(|plan| plan.inputs.get(index))
            .map(|input| input.label.clone())
    }

    /// A new current input starting at char `start` of the read; `done` is
    /// the position of its first event (the input's start may have been
    /// read between two events).
    fn begin_input(
        &mut self,
        start: usize,
        done: usize,
        now: Instant,
    ) {
        self.record_start();
        self.previous_rate = window_rate(&self.input_samples, now).or(self.previous_rate);
        let anchor = match self.samples.back() {
            // The previous input ended between its last event and this one.
            Some(&(time, previous)) => (time, start.clamp(previous, done.max(previous))),
            None => (now, done.max(self.done)),
        };
        self.input_samples.clear();
        self.input_samples.push_back(anchor);
        self.input_start = Some(anchor);
        self.start_recorded = false;
        self.checkpoints.clear();
    }

    /// Add the cost of the current input's observed start to `start_cost`.
    fn record_start(&mut self) {
        if self.start_recorded {
            return;
        }
        let (Some((start_time, start_done)), Some(&(time, done))) =
            (self.input_start, self.input_samples.back())
        else {
            return;
        };
        let seconds = time.saturating_duration_since(start_time).as_secs_f64();
        if done > start_done && seconds > 0.0 {
            self.start_cost.0 += done - start_done;
            self.start_cost.1 += seconds;
            self.start_recorded = true;
        }
    }

    fn advance(
        &mut self,
        done: usize,
        now: Instant,
    ) {
        if done > self.done {
            self.done = done;
            self.last_progress = Some(now);
        }
        for samples in [&mut self.samples, &mut self.input_samples] {
            samples.push_back((now, self.done));
            // Keep one sample at or before the window's start as its anchor.
            while samples.len() > MAX_SAMPLES
                || samples
                    .get(1)
                    .is_some_and(|(time, _)| now.saturating_duration_since(*time) >= ETA_WINDOW)
            {
                samples.pop_front();
            }
        }
        if self
            .input_start
            .is_some_and(|(_, start)| self.done >= start + INPUT_START_CHARS)
        {
            self.record_start();
        }
        if let Some((start_time, start_done)) = self.input_start {
            let chars = self.done.saturating_sub(start_done);
            let next = self.checkpoints.last().map_or(FIT_MIN_CHARS as f64 / FIT_SPAN, |&(_, last)| {
                last as f64 * CHECKPOINT_RATIO
            });
            let seconds = now.saturating_duration_since(start_time).as_secs_f64();
            if chars as f64 >= next && seconds > 0.0 {
                self.checkpoints.push((seconds, chars));
            }
        }
    }

    /// The cost exponent `p` of the current input (`t ≈ c·xᵖ` from its
    /// start): the least-squares slope of `ln t` over `ln x` of the
    /// checkpoints within [`FIT_SPAN`] below the latest one, clamped to
    /// [`EXPONENT_BOUNDS`]; `None` before [`FIT_MIN_CHARS`] or with fewer
    /// than three checkpoints.
    fn exponent(&self) -> Option<f64> {
        let &(_, last) = self.checkpoints.last()?;
        if last < FIT_MIN_CHARS {
            return None;
        }
        let points: Vec<(f64, f64)> = self
            .checkpoints
            .iter()
            .filter(|&&(_, chars)| chars as f64 * FIT_SPAN >= last as f64)
            .map(|&(seconds, chars)| ((chars as f64).ln(), seconds.ln()))
            .collect();
        if points.len() < 3 {
            return None;
        }
        let n = points.len() as f64;
        let (mx, my) = points
            .iter()
            .fold((0.0, 0.0), |(x, y), (px, py)| (x + px / n, y + py / n));
        let (sxy, sxx) = points.iter().fold((0.0, 0.0), |(sxy, sxx), (px, py)| {
            (sxy + (px - mx) * (py - my), sxx + (px - mx) * (px - mx))
        });
        (sxx > 0.0).then(|| (sxy / sxx).clamp(EXPONENT_BOUNDS.0, EXPONENT_BOUNDS.1))
    }

    fn total(&self) -> usize {
        let planned = self.plan.as_ref().map_or(0, ReadPlan::total_chars);
        planned.max(self.event_total)
    }

    /// The state at `now`. The ETA is only meaningful while reading: in the
    /// `Finishing` and `Saving` phases it is `Remaining(0)`. While reading,
    /// the shown ETA is rounded and only re-anchored on a large change or
    /// every [`ETA_ANCHOR_AGE`], so it counts down steadily.
    pub fn snapshot(
        &mut self,
        now: Instant,
    ) -> ProgressSnapshot {
        let total = self.total();
        let phase = if self.saving.is_some() {
            ProgressPhase::Saving
        } else if total > 0 && self.done >= total {
            ProgressPhase::Finishing
        } else {
            ProgressPhase::Reading
        };
        let elapsed = now.saturating_duration_since(self.start);
        let eta = if phase != ProgressPhase::Reading {
            self.shown = None;
            Eta::Remaining(Duration::ZERO)
        } else {
            let estimate = self.estimate(now, elapsed, total);
            self.display(estimate, now)
        };
        ProgressSnapshot {
            phase,
            input: self.input,
            inputs: self
                .plan
                .as_ref()
                .map_or(self.event_inputs, ReadPlan::len),
            label: self.label.clone(),
            done: self.done,
            total,
            elapsed,
            eta,
        }
    }

    /// The unrounded estimate at `now`. With a plan, the current input is
    /// estimated by its own rate and later inputs by the cost per char
    /// observed at the start of inputs (the cost restarts with every input);
    /// without one, by the rate of the whole read.
    fn estimate(
        &self,
        now: Instant,
        elapsed: Duration,
        total: usize,
    ) -> Eta {
        if elapsed < ETA_MIN_ELAPSED {
            return Eta::Estimating;
        }
        if self
            .last_progress
            .is_some_and(|last| now.saturating_duration_since(last) >= STALL_AFTER)
        {
            return Eta::Stalled;
        }
        let remaining = match (&self.plan, self.input) {
            (Some(plan), Some(index)) => self.planned_remaining(plan, index, now, total),
            _ => window_rate(&self.samples, now)
                .map(|rate| total.saturating_sub(self.done) as f64 / rate),
        };
        remaining.map_or(Eta::Estimating, |seconds| {
            Eta::Remaining(Duration::from_secs_f64(seconds))
        })
    }

    fn planned_remaining(
        &self,
        plan: &ReadPlan,
        index: usize,
        now: Instant,
        total: usize,
    ) -> Option<f64> {
        let start_rate =
            (self.start_cost.1 > 0.0).then_some(self.start_cost.0 as f64 / self.start_cost.1);
        let current_rate = window_rate(&self.input_samples, now)
            .or(start_rate)
            .or(self.previous_rate)?;
        let later_rate = start_rate.unwrap_or(current_rate);
        let current_end = plan.chars_before(index + 1).clamp(self.done, total.max(self.done));
        let current = self
            .power_remaining(current_end, now)
            .unwrap_or((current_end - self.done) as f64 / current_rate);
        let later = total.saturating_sub(current_end) as f64 / later_rate;
        Some(current + later)
    }

    /// The remaining time of the current input up to char `end` of the read
    /// by its fitted cost exponent: `t(x)·((n/x)ᵖ − 1)` for `x` chars read in
    /// `t(x)` seconds of an input of `n` chars; `None` before `n/x` is at
    /// most [`FIT_MAX_EXTRAPOLATION`].
    fn power_remaining(
        &self,
        end: usize,
        now: Instant,
    ) -> Option<f64> {
        let p = self.exponent()?;
        let (start_time, start_done) = self.input_start?;
        let x = self.done.checked_sub(start_done).filter(|&x| x > 0)? as f64;
        let n = end.checked_sub(start_done)? as f64;
        if n > FIT_MAX_EXTRAPOLATION * x {
            return None;
        }
        let t = now.saturating_duration_since(start_time).as_secs_f64();
        Some(t * ((n / x).powf(p) - 1.0))
    }

    /// The estimate to show: the anchor counted down to `now`, replaced by
    /// `estimate` when it is [`ETA_ANCHOR_AGE`] old or differs by more than
    /// [`ETA_ANCHOR_TOLERANCE`]; rounded.
    fn display(
        &mut self,
        estimate: Eta,
        now: Instant,
    ) -> Eta {
        let Eta::Remaining(estimate) = estimate else {
            self.shown = None;
            return estimate;
        };
        let counted = self.shown.and_then(|(time, remaining)| {
            let age = now.saturating_duration_since(time);
            let counted = remaining.saturating_sub(age);
            let deviation = (estimate.as_secs_f64() - counted.as_secs_f64()).abs();
            (age < ETA_ANCHOR_AGE && deviation <= ETA_ANCHOR_TOLERANCE * counted.as_secs_f64())
                .then_some(counted)
        });
        let shown = counted.unwrap_or_else(|| {
            self.shown = Some((now, estimate));
            estimate
        });
        Eta::Remaining(round_eta(shown))
    }
}

/// The rate (chars per second) over the window of `samples` at `now`.
fn window_rate(
    samples: &VecDeque<(Instant, usize)>,
    now: Instant,
) -> Option<f64> {
    // The window starts at the last sample at least `ETA_WINDOW` old (or
    // the first one), so a long step between two events keeps a rate.
    let anchor = samples
        .iter()
        .rposition(|(time, _)| now.saturating_duration_since(*time) >= ETA_WINDOW)
        .unwrap_or(0);
    let (&(first_time, first_done), &(last_time, last_done)) =
        (samples.get(anchor)?, samples.back()?);
    let seconds = last_time.saturating_duration_since(first_time).as_secs_f64();
    (last_done > first_done && seconds > 0.0)
        .then(|| (last_done - first_done) as f64 / seconds)
}

/// `remaining` rounded to 5 s below a minute, 15 s below ten minutes, a
/// minute below an hour and five minutes above; at least one step.
fn round_eta(remaining: Duration) -> Duration {
    let seconds = remaining.as_secs_f64();
    let step = match seconds {
        s if s < 60.0 => 5.0,
        s if s < 600.0 => 15.0,
        s if s < 3600.0 => 60.0,
        _ => 300.0,
    };
    Duration::from_secs_f64(((seconds / step).round() * step).max(step))
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        Mutex,
    };

    use super::*;
    use crate::{
        Command,
        Request,
        Session,
        SessionConfig,
        types::SavePolicy,
    };

    fn text(
        text: &str,
        label: &str,
    ) -> Input {
        Input::Text {
            text: text.into(),
            label: Some(label.into()),
        }
    }

    fn progress(
        input: usize,
        chars: usize,
        total: usize,
        request_chars: usize,
        request_total: usize,
        inputs: usize,
    ) -> Event {
        Event::ReadProgress {
            graph: "g".into(),
            request: None,
            input,
            chars,
            total,
            phase: Some(ReadPhase::Reading),
            label: Some(format!("in{input}")),
            inputs: Some(inputs),
            request_chars: Some(request_chars),
            request_total: Some(request_total),
        }
    }

    fn old(
        input: usize,
        chars: usize,
        total: usize,
    ) -> Event {
        Event::ReadProgress {
            graph: "g".into(),
            request: None,
            input,
            chars,
            total,
            phase: None,
            label: None,
            inputs: None,
            request_chars: None,
            request_total: None,
        }
    }

    fn saving(
        request_total: usize,
        inputs: usize,
    ) -> Event {
        Event::ReadProgress {
            graph: "g".into(),
            request: None,
            input: inputs - 1,
            chars: 0,
            total: 0,
            phase: Some(ReadPhase::Saving),
            label: None,
            inputs: Some(inputs),
            request_chars: Some(request_total),
            request_total: Some(request_total),
        }
    }

    fn secs(s: f64) -> Duration {
        Duration::from_secs_f64(s)
    }

    #[test]
    fn request_ids_never_repeat() {
        let ids: std::collections::HashSet<_> = (0..1000).map(|_| unique_request_id()).collect();
        assert_eq!(ids.len(), 1000);
        assert!(ids.iter().all(|id| id >> 32 == u64::from(std::process::id())));
    }

    /// `plan_read` matches the events of a session read by index: labels and
    /// totals of read items, labels of skipped (empty) ones.
    #[test]
    fn plan_equals_session_items() {
        let cases: Vec<(Vec<Input>, Split)> = vec![
            (vec![text("abcab", "a"), text("", "empty"), text("xyx", "b")], Split::None),
            (vec![text("ab\n\n  \ncd\nef\n", "f"), text("gh", "g")], Split::Lines),
            (vec![text("ab\ncd\n\n\nef\n\ngh", "p")], Split::Paragraphs),
            (vec![text("äöü€ä\nöx", "u"), Input::Text { text: "ğğa".into(), label: None }], Split::Lines),
        ];
        for (inputs, split) in cases {
            let plan = plan_read(&inputs, split).unwrap();
            let dir = tempfile::tempdir().unwrap();
            let session = Session::new(SessionConfig::new(dir.path()));
            let events = Arc::new(Mutex::new(Vec::new()));
            let sink = events.clone();
            let response = session.execute_observed(
                Request::new(Command::Read {
                    graph: "g".into(),
                    inputs: inputs.clone(),
                    split,
                    create: true,
                    save: SavePolicy::Auto,
                    steps: false,
                }),
                Arc::new(move |event: &Event| sink.lock().unwrap().push(event.clone())),
            );
            let report = match response.into_result().unwrap() {
                crate::CommandResult::Read(report) => report,
                other => panic!("{other:?}"),
            };
            let mut seen = vec![None; plan.len()];
            for event in events.lock().unwrap().iter() {
                let Event::ReadProgress { input, total, label, inputs, request_total, phase, .. } = event else {
                    continue;
                };
                assert_eq!(*inputs, Some(plan.len()));
                assert_eq!(*request_total, Some(plan.total_chars()));
                if *phase == Some(ReadPhase::Reading) {
                    seen[*input] = Some((label.clone().unwrap(), *total));
                }
            }
            for (index, planned) in plan.inputs.iter().enumerate() {
                match &seen[index] {
                    Some(seen) => assert_eq!(seen, &(planned.label.clone(), planned.chars)),
                    None => {
                        assert_eq!(planned.chars, 0);
                        assert!(report.skipped.contains(&planned.label));
                    },
                }
            }
            let read: Vec<_> = plan.inputs.iter().filter(|input| input.chars > 0).collect();
            assert_eq!(read.len(), report.inputs.len());
            for (planned, reported) in read.iter().zip(&report.inputs) {
                assert_eq!((&planned.label, planned.chars), (&reported.label, reported.chars));
            }
        }
        assert_eq!(plan_read(&[Input::File { path: "x".into() }], Split::None), None);
    }

    #[test]
    fn eta_is_estimated_only_after_two_seconds() {
        let start = Instant::now();
        let mut tracker = ProgressTracker::new(start);
        tracker.update(&progress(0, 0, 1000, 0, 1000, 1), start);
        tracker.update(&progress(0, 500, 1000, 500, 1000, 1), start + secs(1.0));
        let snapshot = tracker.snapshot(start + secs(1.9));
        assert_eq!(snapshot.eta, Eta::Estimating);
        assert_eq!((snapshot.done, snapshot.total, snapshot.percent()), (500, 1000, 50));
    }

    #[test]
    fn constant_rate_gives_the_exact_remaining_time() {
        let start = Instant::now();
        let mut tracker = ProgressTracker::new(start);
        for second in 0..=5 {
            let done = second * 100;
            tracker.update(&progress(0, done, 1000, done, 1000, 1), start + secs(second as f64));
        }
        assert_eq!(tracker.snapshot(start + secs(5.0)).eta, Eta::Remaining(secs(5.0)));
    }

    #[test]
    fn a_slowdown_raises_the_eta() {
        let start = Instant::now();
        let mut tracker = ProgressTracker::new(start);
        let mut done = 0;
        for second in 0..=10 {
            tracker.update(&progress(0, done, 10_000, done, 10_000, 1), start + secs(second as f64));
            done += 100;
        }
        let Eta::Remaining(fast) = tracker.snapshot(start + secs(10.0)).eta else { panic!() };
        for second in 11..=15 {
            done += 10;
            tracker.update(&progress(0, done, 10_000, done, 10_000, 1), start + secs(second as f64));
        }
        let Eta::Remaining(slow) = tracker.snapshot(start + secs(15.0)).eta else { panic!() };
        assert!(slow > fast, "{slow:?} <= {fast:?}");
    }

    #[test]
    fn no_progress_for_ten_seconds_is_stalled() {
        let start = Instant::now();
        let mut tracker = ProgressTracker::new(start);
        tracker.update(&progress(0, 0, 1000, 0, 1000, 1), start);
        // No progress yet (segmentation): still estimating.
        assert_eq!(tracker.snapshot(start + secs(12.0)).eta, Eta::Estimating);
        tracker.update(&progress(0, 100, 1000, 100, 1000, 1), start + secs(13.0));
        tracker.update(&progress(0, 200, 1000, 200, 1000, 1), start + secs(14.0));
        assert!(matches!(tracker.snapshot(start + secs(23.9)).eta, Eta::Remaining(_)));
        assert_eq!(tracker.snapshot(start + secs(24.0)).eta, Eta::Stalled);
    }

    #[test]
    fn totals_come_from_events_without_a_plan() {
        let start = Instant::now();
        let mut tracker = ProgressTracker::new(start);
        assert_eq!(tracker.snapshot(start).percent(), 0);
        tracker.update(&progress(1, 3, 10, 13, 30, 3), start);
        let snapshot = tracker.snapshot(start);
        assert_eq!(
            (snapshot.input, snapshot.inputs, snapshot.label.as_deref(), snapshot.done, snapshot.total),
            (Some(1), 3, Some("in1"), 13, 30)
        );
        assert_eq!(snapshot.phase, ProgressPhase::Reading);
    }

    #[test]
    fn old_events_use_the_counts_of_their_input() {
        let start = Instant::now();
        let mut tracker = ProgressTracker::new(start);
        tracker.update(&old(0, 4, 10), start);
        let snapshot = tracker.snapshot(start);
        assert_eq!((snapshot.done, snapshot.total, snapshot.inputs, snapshot.label), (4, 10, 1, None));

        let plan = ReadPlan {
            inputs: vec![
                PlannedInput { label: "a".into(), chars: 10 },
                PlannedInput { label: "b".into(), chars: 20 },
            ],
        };
        let mut tracker = ProgressTracker::new(start).with_plan(plan);
        tracker.update(&old(1, 5, 20), start);
        let snapshot = tracker.snapshot(start);
        assert_eq!(
            (snapshot.done, snapshot.total, snapshot.inputs, snapshot.label.as_deref()),
            (15, 30, 2, Some("b"))
        );
    }

    #[test]
    fn plan_totals_are_never_shrunk_by_events() {
        let start = Instant::now();
        let plan = ReadPlan {
            inputs: vec![
                PlannedInput { label: "a".into(), chars: 10 },
                PlannedInput { label: "b".into(), chars: 20 },
            ],
        };
        let mut tracker = ProgressTracker::new(start).with_plan(plan);
        assert_eq!(tracker.snapshot(start).total, 30);
        tracker.update(&progress(0, 5, 10, 5, 10, 1), start);
        let snapshot = tracker.snapshot(start);
        assert_eq!((snapshot.done, snapshot.total, snapshot.inputs), (5, 30, 2));
    }

    #[test]
    fn offsets_map_batch_groups() {
        let start = Instant::now();
        let plan = ReadPlan {
            inputs: vec![
                PlannedInput { label: "a".into(), chars: 10 },
                PlannedInput { label: "b".into(), chars: 20 },
                PlannedInput { label: "c".into(), chars: 30 },
            ],
        };
        let mut tracker = ProgressTracker::new(start).with_plan(plan);
        tracker.update_offset(&progress(0, 10, 10, 10, 10, 1), 0, 0, start);
        // Second group: items 1 and 2, starting at char 10.
        let mut event = progress(1, 6, 30, 26, 50, 2);
        if let Event::ReadProgress { label, .. } = &mut event {
            *label = None;
        }
        tracker.update_offset(&event, 1, 10, start);
        let snapshot = tracker.snapshot(start);
        assert_eq!(
            (snapshot.input, snapshot.label.as_deref(), snapshot.done, snapshot.total),
            (Some(2), Some("c"), 36, 60)
        );
    }

    #[test]
    fn reconcile_covers_a_lost_final_event() {
        let start = Instant::now();
        let mut tracker = ProgressTracker::new(start);
        tracker.update(&progress(1, 3, 10, 13, 20, 2), start);
        tracker.reconcile(2, 20, start + secs(1.0));
        let snapshot = tracker.snapshot(start + secs(1.0));
        assert_eq!((snapshot.done, snapshot.total, snapshot.percent()), (20, 20, 100));
        assert_eq!(snapshot.phase, ProgressPhase::Finishing);
    }

    #[test]
    fn done_never_decreases() {
        let start = Instant::now();
        let mut tracker = ProgressTracker::new(start);
        tracker.update(&progress(0, 8, 10, 8, 10, 1), start);
        tracker.update(&progress(0, 5, 10, 5, 10, 1), start);
        tracker.reconcile(0, 2, start);
        assert_eq!(tracker.snapshot(start).done, 8);
        assert_eq!(tracker.snapshot(start).percent(), 80);
    }

    #[test]
    fn phases() {
        let start = Instant::now();
        let mut tracker = ProgressTracker::new(start);
        tracker.update(&progress(0, 10, 10, 10, 10, 1), start);
        let snapshot = tracker.snapshot(start);
        assert_eq!(snapshot.phase, ProgressPhase::Finishing);
        assert_eq!(snapshot.eta, Eta::Remaining(Duration::ZERO));
        tracker.update(&saving(10, 1), start);
        assert_eq!(tracker.snapshot(start).phase, ProgressPhase::Saving);
        // A late reading event of the same group does not end saving.
        tracker.update(&progress(0, 10, 10, 10, 10, 1), start);
        assert_eq!(tracker.snapshot(start).phase, ProgressPhase::Saving);
        // The next group reads on.
        tracker.update_offset(&progress(0, 0, 5, 0, 5, 1), 1, 10, start);
        let snapshot = tracker.snapshot(start);
        assert_eq!((snapshot.phase, snapshot.done, snapshot.total), (ProgressPhase::Reading, 10, 15));
    }

    #[test]
    fn percent_of_empty_reads() {
        let snapshot = |phase| ProgressSnapshot {
            phase,
            input: None,
            inputs: 0,
            label: None,
            done: 0,
            total: 0,
            elapsed: Duration::ZERO,
            eta: Eta::Estimating,
        };
        assert_eq!(snapshot(ProgressPhase::Reading).percent(), 0);
        assert_eq!(snapshot(ProgressPhase::Finishing).percent(), 100);
        let mut almost = snapshot(ProgressPhase::Reading);
        (almost.done, almost.total) = (999, 1000);
        assert_eq!(almost.percent(), 99);
    }

    /// Relative error of an estimate against the actual remaining time.
    fn error(
        eta: Eta,
        actual: f64,
    ) -> f64 {
        let Eta::Remaining(eta) = eta else { return f64::INFINITY };
        (eta.as_secs_f64() - actual).abs() / actual
    }

    /// A simulated read of `sizes` (chars per item, 0 = skipped) at
    /// `cost(item, chars)` seconds per char, with an event every 10 chars,
    /// in batch groups starting at the items `groups`. Returns the largest
    /// relative ETA error from 20% progress while at least 20 s remain
    /// (rounding steps make shorter estimates coarse).
    fn simulate(
        sizes: &[usize],
        cost: impl Fn(usize, usize) -> f64,
        groups: &[usize],
        drop_boundaries: bool,
    ) -> f64 {
        let plan = ReadPlan {
            inputs: sizes
                .iter()
                .enumerate()
                .map(|(index, &chars)| PlannedInput { label: format!("in{index}"), chars })
                .collect(),
        };
        let total = plan.total_chars();
        let start = Instant::now();
        let mut tracker = ProgressTracker::new(start).with_plan(plan.clone());
        // (time, item, chars within the item) of every event.
        let mut events = Vec::new();
        let mut time = 0.0;
        for (index, &size) in sizes.iter().enumerate() {
            let mut chars = 0;
            while size > 0 && chars <= size {
                if !drop_boundaries || (chars != 0 && chars != size) {
                    events.push((time, index, chars));
                }
                for c in chars..(chars + 10).min(size) {
                    time += cost(index, c);
                }
                chars += 10;
            }
        }
        let end = time;
        let mut worst: f64 = 0.0;
        let mut next = 0;
        for second in 0..end.ceil() as usize {
            let now = second as f64;
            while let Some(&(time, index, chars)) = events.get(next)
                && time <= now
            {
                let group = groups.iter().rposition(|&g| g <= index).map_or(0, |g| groups[g]);
                let group_end = groups.iter().find(|&&g| g > index).copied().unwrap_or(sizes.len());
                let char_offset = plan.chars_before(group);
                let request_chars = plan.chars_before(index) - char_offset + chars;
                let request_total = plan.chars_before(group_end) - char_offset;
                let event =
                    progress(index - group, chars, sizes[index], request_chars, request_total, group_end - group);
                tracker.update_offset(&event, group, char_offset, start + secs(time));
                next += 1;
            }
            let snapshot = tracker.snapshot(start + secs(now));
            let actual = end - now;
            if snapshot.done * 5 >= total && actual >= 20.0 {
                worst = worst.max(error(snapshot.eta, actual));
            }
        }
        worst
    }

    #[test]
    fn linear_cost_of_one_input_is_estimated_within_a_quarter() {
        let worst = simulate(&[100_000], |_, _| 0.01, &[0], false);
        assert!(worst <= 0.25, "{worst}");
    }

    /// Superlinear costs of one input (`t = c·x²`, `t = c·x³`) by the
    /// fitted exponent (E3); a rate alone predicts a third of the remaining
    /// time of a quadratic read at 20%.
    #[test]
    fn superlinear_cost_of_one_input_is_estimated_within_a_quarter() {
        let quadratic = simulate(&[20_000], |_, c| 2e-7 * c as f64, &[0], false);
        assert!(quadratic <= 0.25, "quadratic {quadratic}");
        let cubic = simulate(&[20_000], |_, c| 3e-10 * (c as f64).powi(2), &[0], false);
        assert!(cubic <= 0.25, "cubic {cubic}");
    }

    #[test]
    fn small_inputs_before_a_large_one_are_estimated_within_a_quarter() {
        let mut sizes = vec![1000; 10];
        sizes.push(30_000);
        let worst = simulate(&sizes, |_, _| 0.01, &[0], false);
        assert!(worst <= 0.25, "{worst}");
    }

    /// Skipped (empty) items, lost first and last events of every item,
    /// batch groups: the per-input state follows the item changes.
    #[test]
    fn skipped_items_lost_boundaries_and_groups_keep_the_estimate() {
        let sizes = [1000, 0, 2000, 0, 1000, 30_000];
        for (groups, drop_boundaries) in
            [(&[0][..], true), (&[0, 3][..], false), (&[0, 2, 5][..], true)]
        {
            let worst = simulate(&sizes, |_, _| 0.01, groups, drop_boundaries);
            assert!(worst <= 0.25, "{groups:?} {drop_boundaries}: {worst}");
        }
    }

    /// Later items are estimated by the cost at the start of inputs, not by
    /// the rate deep into a long input whose cost grows with its length.
    #[test]
    fn later_items_use_the_cost_at_the_start_of_an_input() {
        let start = Instant::now();
        let plan = ReadPlan {
            inputs: vec![
                PlannedInput { label: "a".into(), chars: 3000 },
                PlannedInput { label: "b".into(), chars: 10_000 },
                PlannedInput { label: "c".into(), chars: 3000 },
            ],
        };
        let mut tracker = ProgressTracker::new(start).with_plan(plan);
        // Item a at 100 chars/s, item b at 100 chars/s for its first 3000
        // chars, then at 10 chars/s.
        let mut time = 0.0;
        for chars in (0..=3000).step_by(100) {
            tracker.update(&progress(0, chars, 3000, chars, 16_000, 3), start + secs(time));
            time += 1.0;
        }
        time -= 1.0;
        for chars in (0..=5000).step_by(10) {
            tracker.update(&progress(1, chars, 10_000, 3000 + chars, 16_000, 3), start + secs(time));
            time += if chars < 3000 { 0.1 } else { 1.0 };
        }
        let now = start + secs(time);
        // Item c: 3000 chars at 100/s, after the rest of item b (by its
        // fitted exponent, E3).
        let Eta::Remaining(estimate) = tracker.estimate(now, now - start, 16_000) else {
            panic!("no estimate");
        };
        let current = tracker.power_remaining(13_000, now).expect("item b is half read");
        assert!((estimate.as_secs_f64() - current - 30.0).abs() < 1e-6, "{estimate:?} {current}");
    }

    /// A reconcile after lost events starts the next item's state; a final
    /// one finishes the read.
    #[test]
    fn reconcile_starts_the_next_item() {
        let start = Instant::now();
        let plan = ReadPlan {
            inputs: vec![
                PlannedInput { label: "a".into(), chars: 1000 },
                PlannedInput { label: "b".into(), chars: 1000 },
                PlannedInput { label: "c".into(), chars: 5000 },
            ],
        };
        let mut tracker = ProgressTracker::new(start).with_plan(plan);
        for second in 0..=5 {
            let chars = second * 100;
            tracker.update(&progress(0, chars, 1000, chars, 7000, 3), start + secs(second as f64));
        }
        // The events of the rest of a and of b are lost.
        tracker.reconcile(2, 2000, start + secs(20.0));
        assert_eq!(tracker.input, Some(1));
        assert_eq!(tracker.input_start, Some((start + secs(5.0), 1000)));
        for second in 21..=30 {
            let chars = (second - 20) * 100;
            tracker.update(&progress(2, chars, 5000, 2000 + chars, 7000, 3), start + secs(second as f64));
        }
        // c: 4000 chars left at 100 chars/s (since its start at 20 s).
        assert_eq!(tracker.snapshot(start + secs(30.0)).eta, Eta::Remaining(secs(40.0)));
        tracker.reconcile(3, 7000, start + secs(31.0));
        let snapshot = tracker.snapshot(start + secs(31.0));
        assert_eq!((snapshot.phase, snapshot.eta), (ProgressPhase::Finishing, Eta::Remaining(Duration::ZERO)));
    }

    #[test]
    fn rounding_steps() {
        for (seconds, rounded) in [
            (1.0, 5),
            (7.4, 5),
            (7.6, 10),
            (59.0, 60),
            (67.0, 60),
            (68.0, 75),
            (599.0, 600),
            (629.0, 600),
            (631.0, 660),
            (3599.0, 3600),
            (3749.0, 3600),
            (3751.0, 3900),
        ] {
            assert_eq!(round_eta(secs(seconds)), secs(rounded as f64), "{seconds}");
        }
    }

    /// 1k-char windows alternating between 0.1 s and 0.9 s: the shown
    /// estimate is re-anchored at most once per 5 s and counts down between
    /// (checked while 20 s remain: 15% of the last seconds is below the
    /// rounding step).
    #[test]
    fn content_spikes_do_not_move_the_anchor() {
        let start = Instant::now();
        let total = 200_000;
        let plan = ReadPlan { inputs: vec![PlannedInput { label: "a".into(), chars: total }] };
        let mut tracker = ProgressTracker::new(start).with_plan(plan);
        let (mut time, mut chars) = (0.0, 0);
        let mut anchors = Vec::new();
        let mut next_tick = 0.0;
        while chars < total {
            let window = if chars / 1000 % 2 == 0 { 0.1 } else { 0.9 };
            tracker.update(&progress(0, chars, total, chars, total, 1), start + secs(time));
            chars += 100;
            time += window / 10.0;
            while next_tick <= time {
                tracker.snapshot(start + secs(next_tick));
                if let Some((anchor, _)) = tracker.shown
                    && anchors.last() != Some(&anchor)
                    && anchor < start + secs(80.0)
                {
                    anchors.push(anchor);
                }
                next_tick += 0.1;
            }
        }
        assert!(anchors.len() > 10);
        for pair in anchors.windows(2) {
            let gap = pair[1] - pair[0];
            assert!(gap >= ETA_ANCHOR_AGE - secs(0.01), "re-anchored after {gap:?} at {:?}", pair[1] - start);
        }
    }

    #[test]
    fn a_large_change_re_anchors() {
        let start = Instant::now();
        let mut tracker = ProgressTracker::new(start);
        assert_eq!(tracker.display(Eta::Remaining(secs(100.0)), start), Eta::Remaining(secs(105.0)));
        // Counted down to 99 s; 90 s is within 15%: the anchor stays.
        assert_eq!(tracker.display(Eta::Remaining(secs(90.0)), start + secs(1.0)), Eta::Remaining(secs(105.0)));
        assert_eq!(tracker.shown, Some((start, secs(100.0))));
        // Counted down to 98 s; 80 s is not.
        assert_eq!(tracker.display(Eta::Remaining(secs(80.0)), start + secs(2.0)), Eta::Remaining(secs(75.0)));
        assert_eq!(tracker.shown, Some((start + secs(2.0), secs(80.0))));
        // Small changes are taken once the anchor is 5 s old.
        tracker.display(Eta::Remaining(secs(76.0)), start + secs(6.9));
        assert_eq!(tracker.shown, Some((start + secs(2.0), secs(80.0))));
        tracker.display(Eta::Remaining(secs(76.0)), start + secs(7.0));
        assert_eq!(tracker.shown, Some((start + secs(7.0), secs(76.0))));
        // No estimate drops the anchor.
        assert_eq!(tracker.display(Eta::Stalled, start + secs(8.0)), Eta::Stalled);
        assert_eq!(tracker.shown, None);
    }

    /// Replays a recorded 1M-char read (reader scaling plan S4, after S1–S5:
    /// 208 s, cost exponent ≈ 1.9; 203 of its steps) and checks the median
    /// relative error of the shown ETA after 20% progress; also reports the
    /// window-rate estimator from before the plan.
    #[test]
    fn replay_the_recorded_1m_read() {
        let rows: Vec<(f64, usize)> = include_str!("../../tests/data/read_trace_1m.csv")
            .lines()
            .skip(1)
            .map(|line| {
                let (ms, chars) = line.split_once(',').unwrap();
                (ms.parse::<f64>().unwrap() / 1000.0, chars.parse().unwrap())
            })
            .collect();
        let &(end, total) = rows.last().unwrap();
        let start = Instant::now();
        let plan = ReadPlan { inputs: vec![PlannedInput { label: "a".into(), chars: total }] };
        let mut old = ProgressTracker::new(start);
        let mut new = ProgressTracker::new(start).with_plan(plan);
        let (mut old_errors, mut new_errors) = (Vec::new(), Vec::new());
        for &(time, chars) in &rows {
            let now = start + secs(time);
            let event = progress(0, chars, total, chars, total, 1);
            old.update(&event, now);
            new.update(&event, now);
            let actual = end - time;
            if chars * 5 >= total && actual > 0.0 {
                old_errors.push(error(old.estimate(now, now - start, total), actual));
                new_errors.push(error(new.snapshot(now).eta, actual));
            }
        }
        let median = |errors: &mut Vec<f64>| {
            errors.sort_by(f64::total_cmp);
            errors[errors.len() / 2]
        };
        assert!(!old_errors.is_empty());
        println!(
            "1M replay, median relative ETA error after 20%: old {:.3}, new {:.3} ({} points)",
            median(&mut old_errors),
            median(&mut new_errors),
            new_errors.len(),
        );
        // Without the fitted exponent (E3) the estimate is 0.37 off.
        assert!(median(&mut new_errors) <= 0.25);
    }
}
