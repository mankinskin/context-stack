//! Roots of the reads running on the graphs, for the queries beside them.

use std::sync::Arc;

use super::Inner;
use crate::graphs::{
    PendingInputs,
    PendingSource,
};

impl Inner {
    /// Reads the pending inputs when a query asks for them (with the graph
    /// held), not when it is admitted.
    pub(super) fn pending_source(&self) -> PendingSource {
        let me = self.me.clone();
        Arc::new(move || me.upgrade().map(|inner| inner.pending_inputs()).unwrap_or_default())
    }

    /// What the running requests finished so far, per graph. Host lock, then
    /// the request's own lock: the order of the host.
    fn pending_inputs(&self) -> PendingInputs {
        let state = self.lock();
        let mut pending = PendingInputs::default();
        for (path, graph) in &state.access {
            for running in &graph.running {
                pending.insert(path.clone(), running.progress.finished_tokens());
            }
        }
        pending
    }
}
