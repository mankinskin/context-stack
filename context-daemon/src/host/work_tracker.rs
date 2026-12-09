use std::time::{
    Duration,
    Instant,
};

use crate::work::{
    Event,
    Models,
    Progress,
    Sample,
    Work,
    apply,
    remaining,
    start,
};

#[derive(Debug)]
pub(crate) struct WorkTracker {
    work: Work,
    progress: Progress,
    models: Models,
    samples: Vec<Sample>,
    admitted_at: Instant,
}

impl WorkTracker {
    pub(crate) fn new(
        work: Work,
        now: Instant,
        models: Models,
    ) -> Self {
        let progress = start(&work, now);
        Self { work, progress, models, samples: Vec::new(), admitted_at: now }
    }

    fn transition(
        &mut self,
        event: Event<'_>,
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

    pub(crate) fn load_ready(
        &mut self,
        measured: Option<(u64, Duration)>,
        now: Instant,
    ) -> Vec<Sample> {
        // R3 still publishes this sample directly, even if the request fails later.
        self.transition(Event::LoadReady { measured }, now)
    }

    pub(crate) fn update(
        &mut self,
        event: Event<'_>,
        now: Instant,
    ) {
        let samples = self.transition(event, now);
        self.samples.extend(samples);
    }

    pub(super) fn reconcile_read_create(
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

    #[cfg(test)]
    pub(crate) fn work(&self) -> &Work {
        &self.work
    }

    #[cfg(test)]
    pub(crate) fn phase_size(
        &self,
        index: usize,
    ) -> Option<f64> {
        self.progress.phase_size(&self.work, index)
    }

    #[cfg(test)]
    pub(crate) fn current_phase(&self) -> Option<crate::work::Phase> {
        self.progress.current(&self.work).map(|phase| phase.phase)
    }
}
