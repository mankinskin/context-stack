//! Folding events into the state of a [`ProgressTracker`].

use std::{
    collections::VecDeque,
    time::Instant,
};

use super::{
    CHECKPOINT_RATIO,
    ETA_WINDOW,
    EXPONENT_BOUNDS,
    FIT_MIN_CHARS,
    FIT_SPAN,
    INPUT_START_CHARS,
    MAX_SAMPLES,
    ProgressTracker,
    ReadPlan,
    estimate::window_rate,
};
use crate::event::{
    Event,
    ReadPhase,
};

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
    pub(super) fn exponent(&self) -> Option<f64> {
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

    pub(super) fn total(&self) -> usize {
        let planned = self.plan.as_ref().map_or(0, ReadPlan::total_chars);
        planned.max(self.event_total)
    }
}
