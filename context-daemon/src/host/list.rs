use std::time::Instant;

use super::{
    Inner,
    work_tracker::WorkTracker,
};
use crate::work::{
    Event,
    Fixed,
    Work,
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
        let mut tracker = self.list_work_tracker(work, started);
        tracker.update(Event::BeginFixed(Fixed::List), started);
        let response = self.session.execute(request);
        if let Outcome::Ok(CommandResult::Graphs { graphs }) = &response.outcome {
            let now = self.clock.now();
            tracker.update(Event::CompleteFixed {
                phase: Fixed::List,
                size: Some(graphs.len().max(1) as f64),
                elapsed: now.saturating_duration_since(started),
            }, now);
            let store = self.session.store().dir().to_path_buf();
            let mut state = self.lock();
            let models = state.models.entry(store).or_default();
            models.train(tracker.finish(now, true));
        }
        response
    }
    pub(super) fn list_work_tracker(
        &self,
        work: Work,
        now: Instant,
    ) -> WorkTracker {
        let store = self.session.store().dir().to_path_buf();
        let models = self.lock().models.get(&store).cloned().unwrap_or_default();
        WorkTracker::new(work, now, models)
    }

    #[cfg(test)]
    pub(super) fn list_models(&self) -> crate::work::Models {
        let store = self.session.store().dir().to_path_buf();
        self.lock().models.get(&store).cloned().unwrap_or_default()
    }

    #[cfg(test)]
    pub(super) fn set_list_models(&self, models: crate::work::Models) {
        let store = self.session.store().dir().to_path_buf();
        self.lock().models.insert(store, models);
    }
}
