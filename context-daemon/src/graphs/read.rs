//! Reading text into a graph.

use std::sync::Arc;

use context_trace::positioned::GraphRead;

use super::{
    LoadedGraph,
    Graphs,
};
use context_api::{
    error::ApiError,
    input::Sequence,
    event::{
        Event,
        EventSink,
    },
    types::{
        ReadReport,
        SavePolicy,
    },
};

use crate::{
    ops::{
        self,
        read::{ReadSignal, SignalSink},
    },
    host::read_progress::ReadProgress,
    store::OpenMode,
};

impl Graphs {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn read(
        &self,
        id: Option<u64>,
        graph: &str,
        sequences: Vec<Sequence>,
        create: bool,
        save: SavePolicy,
        steps: bool,
        observed: Option<&EventSink>,
        signals: Option<&SignalSink>,
    ) -> Result<ReadReport, ApiError> {
        self.read_into(id, graph, None, sequences, create, save, steps, observed, signals)
    }

    /// [`Self::read`] into `slot` if given (a slot this command created),
    /// else into the session's slot of `graph`. Progress events go to the
    /// session's sink and to `observed`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn read_into(
        &self,
        id: Option<u64>,
        graph: &str,
        slot: Option<Arc<LoadedGraph>>,
        sequences: Vec<Sequence>,
        create: bool,
        save: SavePolicy,
        steps: bool,
        observed: Option<&EventSink>,
        signals: Option<&SignalSink>,
    ) -> Result<ReadReport, ApiError> {
        let found = match slot {
            Some(slot) => Ok(slot),
            None => self.loaded(graph, OpenMode::Exclusive),
        };
        let slot = match found {
            Err(ApiError::GraphNotFound { .. }) if create => {
                let slot = self.create(graph, false)?;
                if let Some(sink) = signals {
                    sink(&ReadSignal::Created);
                }
                slot
            },
            result => result?,
        };
        let name = slot.location.name.clone();

        let mut open = self.write_access(&slot)?;
        let before = slot.graph.read().vertex_count();
        let mut legacy = ReadProgress::new(name.clone(), id);
        let mut progress = |signal: ReadSignal| {
            if let Some(sink) = signals {
                sink(&signal);
            }
            if (self.events.is_some() || observed.is_some()) && let Some(event) = legacy.update(&signal) {
                if let Some(sink) = observed {
                    sink(&event);
                }
                self.emit(event);
            }
        };
        let mut meta = open.meta.clone();
        let outcome = ops::read::read_items(&slot.graph, &mut meta, sequences, steps, &mut progress);
        open.meta = meta;
        let (after, generation) = {
            let graph = slot.graph.read();
            (graph.vertex_count(), graph.generation().base)
        };
        if !outcome.inputs.is_empty() {
            open.mark_dirty();
            slot.publish(&open);
            self.emit(Event::GraphChanged {
                graph: name.clone(),
                generation,
                vertex_count: after,
                new_inputs: outcome.inputs.iter().map(|input| input.id).collect(),
            });
        }
        let saved = if open.is_dirty() && self.should_save(save) {
            progress(ReadSignal::Saving);
            let report = open.save()?;
            slot.publish(&open);
            self.emit(Event::Saved {
                graph: name.clone(),
                generation: report.generation,
            });
            Some(report)
        } else {
            None
        };
        Ok(ReadReport {
            graph: name,
            inputs: outcome.inputs,
            skipped: outcome.skipped,
            vertex_count_before: before,
            vertex_count_after: after,
            saved,
        })
    }
}
