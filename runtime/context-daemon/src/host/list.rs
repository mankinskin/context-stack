use std::{
    sync::Arc,
    time::Instant,
};

use super::{
    Inner,
    state::ModelKey,
};
use crate::work::{
    Event,
    Fixed,
    Work,
    WorkTracker,
};
use context_api::command::{
    CommandResult,
    Outcome,
    Request,
    Response,
};

impl Inner {
    pub(super) fn execute_list(&self, request: Request) -> Response {
        let work = Work::for_command(&request.command, 0);
        let started = self.clock.now();
        let mut tracker = self.list_tracker(work, started);
        tracker.update(Event::BeginFixed(Fixed::List), started);
        let response = self.graphs.execute_with(request, self.pending_source());
        if let Outcome::Ok(CommandResult::Graphs { graphs }) = &response.outcome {
            let now = self.clock.now();
            tracker.update(Event::CompleteFixed {
                phase: Fixed::List,
                size: Some(graphs.len().max(1) as f64),
                elapsed: now.saturating_duration_since(started),
            }, now);
            let samples = tracker.finish(now, true);
            if !samples.is_empty() {
                let mut state = self.lock();
                let models = state.models.entry(ModelKey::Store).or_default();
                Arc::make_mut(models).train(samples);
            }
        }
        response
    }
    pub(super) fn list_tracker(
        &self,
        work: Work,
        now: Instant,
    ) -> WorkTracker {
        let models = self.lock().models.get(&ModelKey::Store).cloned().unwrap_or_default();
        WorkTracker::new(work, now, models)
    }

    #[cfg(test)]
    pub(super) fn list_models(&self) -> crate::work::Models {
        self.lock().models.get(&ModelKey::Store).map(|models| (**models).clone()).unwrap_or_default()
    }

    #[cfg(test)]
    pub(super) fn set_list_models(&self, models: crate::work::Models) {
        self.lock().models.insert(ModelKey::Store, Arc::new(models));
    }
}
