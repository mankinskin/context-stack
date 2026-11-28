//! Read progress for displays: request ids, the plan of a read, and a
//! tracker folding [`Event::ReadProgress`] events into an overall state
//! with an estimate of the remaining time. Pure code without I/O, shared by
//! the CLI and the MCP server.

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
    /// All chars are read and no save was announced (dry run, manual save,
    /// a finished batch group).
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

    fn advance(
        &mut self,
        done: usize,
        now: Instant,
    ) {
        if done > self.done {
            self.done = done;
            self.last_progress = Some(now);
        }
        self.samples.push_back((now, self.done));
        // Keep one sample at or before the window's start as its anchor.
        while self.samples.len() > MAX_SAMPLES
            || self
                .samples
                .get(1)
                .is_some_and(|(time, _)| now.saturating_duration_since(*time) >= ETA_WINDOW)
        {
            self.samples.pop_front();
        }
    }

    fn total(&self) -> usize {
        let planned = self.plan.as_ref().map_or(0, ReadPlan::total_chars);
        planned.max(self.event_total)
    }

    /// The state at `now`. The ETA is only meaningful while reading: in the
    /// `Finishing` and `Saving` phases it is `Remaining(0)`.
    pub fn snapshot(
        &self,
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
            Eta::Remaining(Duration::ZERO)
        } else {
            self.eta(now, elapsed, total)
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

    fn eta(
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
        // The window starts at the last sample at least `ETA_WINDOW` old (or
        // the first one), so a long step between two events keeps a rate.
        let anchor = self
            .samples
            .iter()
            .rposition(|(time, _)| now.saturating_duration_since(*time) >= ETA_WINDOW)
            .unwrap_or(0);
        let (Some(&(first_time, first_done)), Some(&(last_time, last_done))) =
            (self.samples.get(anchor), self.samples.back())
        else {
            return Eta::Estimating;
        };
        let seconds = last_time.saturating_duration_since(first_time).as_secs_f64();
        if last_done <= first_done || seconds <= 0.0 {
            return Eta::Estimating;
        }
        let rate = (last_done - first_done) as f64 / seconds;
        let remaining = total.saturating_sub(self.done) as f64 / rate;
        Eta::Remaining(Duration::from_secs_f64(remaining))
    }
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
                    dry_run: false,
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
}
