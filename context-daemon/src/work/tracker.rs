use std::time::{Duration, Instant};

use crate::ops::read::ReadSignal;

use super::{CostCurve, Kind, Models, Phase, Work, model::seconds_to_duration};

const FIT_MIN_CHARS: usize = 2_000;
const CHECKPOINT_RATIO: f64 = std::f64::consts::SQRT_2;
const FIT_SPAN: f64 = 4.0;
const FIT_MAX_EXTRAPOLATION: f64 = 5.0;

/// Per-admitted-request phase and read-item progress. This deliberately
/// consumes the reader's post-split signals, not a second split plan.
#[derive(Debug, Clone)]
pub(crate) struct WorkTracker {
    work: Work,
    phase_index: usize,
    phase_started: Instant,
    resolution_progress: Option<(f64, f64)>,
    items: Vec<(String, usize)>,
    items_known: bool,
    item_index: Option<usize>,
    item_start_done: usize,
    done: usize,
    last_checkpoint: usize,
    checkpoints: CostCurve,
    checkpoint_started: Option<Instant>,
    last_progress_at: Option<Instant>,
    models: Models,
    pending_samples: Vec<(Kind, f64, f64)>,
}

impl WorkTracker {
    pub(crate) fn new(work: Work, now: Instant, models: Models) -> Self {
        Self {
            work,
            phase_index: 0,
            phase_started: now,
            resolution_progress: None,
            items: Vec::new(),
            items_known: false,
            item_index: None,
            item_start_done: 0,
            done: 0,
            last_checkpoint: 0,
            checkpoints: CostCurve::new(1.0, 1.0, (1.0, 3.5)).with_fit_span(FIT_SPAN),
            checkpoint_started: None,
            last_progress_at: None,
            models,
            pending_samples: Vec::new(),
        }
    }

    pub(crate) fn signal(&mut self, signal: &ReadSignal, now: Instant, _models: &mut Models) {
        match signal {
            ReadSignal::Resolving => {
                self.enter_phase(Phase::Resolving, now);
                self.resolution_progress = None;
            }
            ReadSignal::ResolutionProgress {
                input, completed, size, copied
            } => {
                if self.current_kind() == Some(Kind::Resolve) {
                    let phase = &self.work.phases[self.phase_index];
                    let total = phase.resolution_total(*input, *completed, *size);
                    let done = completed.saturating_add((*copied).min(*size)) as f64;
                    self.resolution_progress = Some((done.min(total), total));
                }
            }
            ReadSignal::Resolved { bytes } => {
                if self.current_kind() == Some(Kind::Resolve) {
                    self.work.resolved_save(*bytes);
                    self.record_phase(
                        Kind::Resolve,
                        *bytes as f64,
                        now.saturating_duration_since(self.phase_started),
                    );
                    self.phase_index += 1;
                    self.phase_started = now;
                }
            }
            ReadSignal::Created => {
                if let Some(kind @ (Kind::Create | Kind::ReadCreate)) = self.current_kind() {
                    self.record_phase(
                        kind,
                        1.0,
                        now.saturating_duration_since(self.phase_started),
                    );
                    self.phase_index += 1;
                    self.phase_started = now;
                }
            }
            ReadSignal::Items { items } => {
                self.items = items.clone();
                self.items_known = true;
                self.enter_phase(Phase::Reading, now);
            }
            ReadSignal::Item { index } => {
                self.finish_item(now);
                self.item_index = Some(*index);
                self.item_start_done = self.done;
                self.checkpoints = CostCurve::new(1.0, 1.0, (1.0, 3.5)).with_fit_span(FIT_SPAN);
                self.last_checkpoint = 0;
                self.checkpoint_started = Some(now);
                self.last_progress_at = Some(now);
                self.enter_phase(Phase::Reading, now);
            }
            ReadSignal::Chars { done } => {
                if *done > self.done {
                    self.done = *done;
                    self.last_progress_at = Some(now);
                }
            }
            ReadSignal::Saving => {
                self.finish_item(now);
                self.enter_phase(Phase::Saving, now);
            }
        }
        if self.item_index.is_some() && self.done > self.item_start_done {
            if let Some(start) = self.checkpoint_started {
                let progressed = self.done - self.item_start_done;
                let threshold = if self.last_checkpoint == 0 {
                    FIT_MIN_CHARS / FIT_SPAN as usize
                } else {
                    (self.last_checkpoint as f64 * CHECKPOINT_RATIO).ceil() as usize
                };
                let elapsed = now.saturating_duration_since(start).as_secs_f64();
                if progressed >= threshold.max(1) && elapsed > 0.0 {
                    self.checkpoints.observe(progressed as f64, elapsed);
                    self.last_checkpoint = progressed;
                }
            }
        }
    }

    pub(crate) fn enter_phase(&mut self, phase: Phase, now: Instant) {
        if let Some(index) = self.work.phases.iter().position(|p| p.phase == phase) {
            self.phase_index = index;
            self.phase_started = now;
        }
    }

    pub(crate) fn reconcile_read_create(&mut self, graph_loaded: bool, graph_bytes: Option<u64>) {
        self.work.reconcile_read_create(graph_loaded, graph_bytes);
    }

    #[cfg(test)]
    pub(crate) fn work(&self) -> &Work {
        &self.work
    }

    fn current_kind(&self) -> Option<Kind> {
        self.work.phases.get(self.phase_index).map(|phase| phase.kind)
    }

    #[cfg(test)]
    pub(crate) fn current_phase(&self) -> Option<Phase> {
        self.work.phases.get(self.phase_index).map(|phase| phase.phase)
    }

    pub(crate) fn record_phase(&mut self, kind: Kind, size: f64, duration: Duration) {
        let seconds = duration.as_secs_f64();
        if size > 0.0 && seconds.is_finite() && seconds > 0.0 {
            self.models.observe(kind, size, seconds);
            self.pending_samples.push((kind, size, seconds));
        }
    }

    fn finish_item(&mut self, now: Instant) {
        let Some(index) = self.item_index.take() else {
            return;
        };
        let chars = self.done.saturating_sub(self.item_start_done);
        let expected = self.items.get(index).map_or(chars, |(_, size)| *size);
        let elapsed = self
            .checkpoint_started
            .map(|start| now.saturating_duration_since(start).as_secs_f64())
            .unwrap_or_default();
        if expected > 0 && elapsed > 0.0 {
            self.models.observe(Kind::Read, expected as f64, elapsed);
            self.pending_samples
                .push((Kind::Read, expected as f64, elapsed));
        }
    }

    pub(crate) fn finish(&mut self, now: Instant, models: &mut Models, success: bool) {
        self.finish_item(now);
        if success {
            for (kind, size, seconds) in self.pending_samples.drain(..) {
                models.observe(kind, size, seconds);
            }
        } else {
            self.pending_samples.clear();
        }
    }

    pub(crate) fn remaining(&self, now: Instant) -> Duration {
        let Some(current) = self.work.phases.get(self.phase_index) else {
            return Duration::ZERO;
        };
        let mut seconds = 0.0;
        if current.phase == Phase::Reading && self.item_index.is_some() {
            let index = self.item_index.unwrap();
            let size = self.items.get(index).map_or(0, |(_, size)| *size);
            let progressed = self.done.saturating_sub(self.item_start_done);
            let curve = self.models.curve(Kind::Read);
            let model_remaining =
                (curve.predict(size as f64) - curve.predict(progressed as f64)).max(0.0);
            let current_remaining = if progressed > 0
                && progressed >= FIT_MIN_CHARS
                && size as f64 / progressed as f64 <= FIT_MAX_EXTRAPOLATION
                && self.checkpoints.sample_count() >= 3
            {
                (self.checkpoints.predict(size as f64)
                    - self.checkpoints.predict(progressed as f64))
                .max(0.0)
            } else {
                model_remaining
            };
            seconds += (current_remaining
                - self.last_progress_at.map_or(0.0, |at| {
                    now.saturating_duration_since(at).as_secs_f64()
                }))
            .max(0.0);
            seconds += self
                .items
                .iter()
                .skip(index + 1)
                .map(|(_, chars)| self.models.curve(Kind::Read).predict(*chars as f64))
                .sum::<f64>();
        } else if current.phase == Phase::Resolving {
            let (done, total) = self
                .resolution_progress
                .unwrap_or((0.0, current.sample_size()));
            let left = (total - done).max(0.0);
            if left > 0.0 && total > 0.0 {
                let elapsed = now.saturating_duration_since(self.phase_started).as_secs_f64();
                seconds += if done >= 4096.0 && done / total >= 0.2 && elapsed > 0.0 {
                    elapsed * (left / done)
                } else {
                    self.models.curve(Kind::Resolve).predict(total) * (left / total)
                };
            }
        } else if current.phase == Phase::Reading {
            seconds += if self.items_known {
                self.items.iter().map(|(_, chars)| self.models.curve(Kind::Read).predict(*chars as f64)).sum()
            } else {
                self.models.predict_phase(current)
            };
        } else {
            seconds += (self.models.predict_phase(current)
                - now
                    .saturating_duration_since(self.phase_started)
                    .as_secs_f64())
            .max(0.0);
        }
        for phase in self.work.phases.iter().skip(self.phase_index + 1) {
            seconds += self.models.predict_phase(phase);
        }
        seconds_to_duration(seconds)
    }
}
