//! Reading text into a graph.

use std::sync::Arc;

use context_trace::positioned::GraphRead;

use super::{
    GraphSlot,
    Session,
};
use context_api::{
    error::ApiError,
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
        read::Item,
    },
    store::OpenMode,
};

impl Session {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn read(
        &self,
        id: Option<u64>,
        graph: &str,
        items: Vec<Item>,
        create: bool,
        save: SavePolicy,
        steps: bool,
        observed: Option<&EventSink>,
    ) -> Result<ReadReport, ApiError> {
        self.read_into(id, graph, None, items, create, save, steps, observed)
    }

    /// [`Self::read`] into `slot` if given (a slot this command created),
    /// else into the session's slot of `graph`. Progress events go to the
    /// session's sink and to `observed`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn read_into(
        &self,
        id: Option<u64>,
        graph: &str,
        slot: Option<Arc<GraphSlot>>,
        items: Vec<Item>,
        create: bool,
        save: SavePolicy,
        steps: bool,
        observed: Option<&EventSink>,
    ) -> Result<ReadReport, ApiError> {
        let progress = |event: Event| {
            if let Some(sink) = observed {
                sink(&event);
            }
            self.emit(event);
        };
        let emit: Option<&dyn Fn(Event)> = (self.events.is_some() || observed.is_some())
            .then_some(&progress as &dyn Fn(Event));
        let found = match slot {
            Some(slot) => Ok(slot),
            None => self.slot(graph, OpenMode::Exclusive),
        };
        let slot = match found {
            Err(ApiError::GraphNotFound { .. }) if create => self.create_slot(graph, false)?,
            result => result?,
        };
        let name = slot.location.name.clone();

        let mut open = self.writer(&slot)?;
        let before = slot.graph.read().vertex_count();
        let saving = emit.map(|_| ops::read::saving_event(&name, id, &items));
        let mut meta = open.meta.clone();
        let outcome = ops::read::read_items(&slot.graph, &mut meta, items, steps, &name, id, emit);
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
            if let Some(saving) = saving {
                progress(saving);
            }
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
