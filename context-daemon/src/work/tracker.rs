//! Pure per-request progress and sample collection; callers supply the time.

use std::{
    sync::Arc,
    time::{
        Duration,
        Instant,
    },
};

use super::{
    Event,
    Fixed,
    Kind,
    Models,
    Phase,
    Progress,
    Sample,
    Work,
    apply,
    loading_remaining,
    remaining,
    start,
};

#[derive(Debug)]
pub(crate) struct WorkTracker {
    work: Work,
    progress: Progress,
    models: Arc<Models>,
    samples: Vec<Sample>,
    admitted_at: Instant,
}

impl WorkTracker {
    pub(crate) fn new(
        work: Work,
        now: Instant,
        models: Arc<Models>,
    ) -> Self {
        let progress = start(&work, now);
        Self { work, progress, models, samples: Vec::new(), admitted_at: now }
    }

    fn transition(
        &mut self,
        event: Event,
        now: Instant,
    ) -> Vec<Sample> {
        let (progress, samples) = apply(
            &self.work,
            std::mem::take(&mut self.progress),
            &self.models,
            event,
            now,
        );
        self.progress = progress;
        samples
    }

    pub(crate) fn update(
        &mut self,
        event: Event,
        now: Instant,
    ) -> Option<Phase> {
        let before = self.current_phase();
        let samples = self.transition(event, now);
        self.samples.extend(samples);
        self.current_phase().filter(|after| Some(*after) != before)
    }

    pub(crate) fn begin_load(
        &mut self,
        bytes: u64,
        now: Instant,
    ) {
        self.work = self.work.clone().with_load(bytes);
        self.progress = start(&self.work, now);
    }

    pub(crate) fn reconcile_read_create(
        &mut self,
        loaded: bool,
        bytes: Option<u64>,
    ) {
        if self.progress.untouched() && self.samples.is_empty() {
            self.work = self.work.reconcile_read_create(loaded, bytes);
            self.progress = start(&self.work, self.admitted_at);
        }
    }

    pub(crate) fn finish(
        &mut self,
        now: Instant,
        success: bool,
    ) -> Vec<Sample> {
        self.update(Event::Finish, now);
        let samples = std::mem::take(&mut self.samples);
        if success { samples } else { Vec::new() }
    }

    pub(crate) fn remaining(
        &self,
        now: Instant,
    ) -> Duration {
        remaining(&self.work, &self.progress, &self.models, now)
    }

    pub(crate) fn loading_remaining(
        &self,
        now: Instant,
    ) -> Duration {
        loading_remaining(&self.work, &self.progress, &self.models, now)
    }

    pub(crate) fn complete_save(
        &mut self,
        bytes: u64,
        now: Instant,
    ) {
        if let Some(started) = self.progress.fixed_started(&self.work, Kind::Save) {
            self.update(Event::CompleteFixed {
                phase: Fixed::Save,
                size: Some(bytes as f64),
                elapsed: now.saturating_duration_since(started),
            }, now);
        }
    }

    #[cfg(test)]
    pub(crate) fn work(&self) -> &Work {
        &self.work
    }

    pub(crate) fn current_phase(&self) -> Option<Phase> {
        self.progress.current(&self.work).map(|phase| phase.phase)
    }

    pub(crate) fn amount(&self) -> Option<(u64, u64, &'static str, Option<usize>)> {
        self.progress.amount(&self.work)
    }

    pub(crate) fn models(&self) -> &Arc<Models> {
        &self.models
    }
}
