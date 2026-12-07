//! The snapshot and the estimate of the remaining time.

use std::{
    collections::VecDeque,
    time::{
        Duration,
        Instant,
    },
};

use super::{
    ETA_ANCHOR_AGE,
    ETA_ANCHOR_TOLERANCE,
    ETA_MIN_ELAPSED,
    ETA_WINDOW,
    Eta,
    FIT_MAX_EXTRAPOLATION,
    ProgressPhase,
    ProgressSnapshot,
    ProgressTracker,
    ReadPlan,
    STALL_AFTER,
};

impl ProgressTracker {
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
    pub(super) fn estimate(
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
    pub(super) fn power_remaining(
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
    pub(super) fn display(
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
pub(super) fn window_rate(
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
pub(super) fn round_eta(remaining: Duration) -> Duration {
    let seconds = remaining.as_secs_f64();
    let step = match seconds {
        s if s < 60.0 => 5.0,
        s if s < 600.0 => 15.0,
        s if s < 3600.0 => 60.0,
        _ => 300.0,
    };
    Duration::from_secs_f64(((seconds / step).round() * step).max(step))
}
