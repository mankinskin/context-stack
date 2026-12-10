//! Reading text into a graph.

use std::sync::Arc;

use context_telemetry::emit;
use context_trace::positioned::GraphRead;

use super::{
    Graphs,
    LoadedGraph,
};
use context_api::{
    error::ApiError,
    input::Sequence,
    types::{
        ReadReport,
        SavePolicy,
    },
};

use crate::{
    host::{
        GraphChanged,
        GraphSaved,
    },
    ops,
    signals::{
        RequestCreated,
        RequestSaving,
    },
    store::OpenMode,
};

/// Where a read writes its sequences.
pub(super) enum Target {
    /// The loaded graph of the name, created first if `create` is set and it
    /// does not exist.
    Named { create: bool },
    /// The graph this command created (and still holds the lock of).
    Created(Arc<LoadedGraph>),
}

pub(super) struct ReadJob {
    pub graph: String,
    pub sequences: Vec<Sequence>,
    pub target: Target,
    pub save: SavePolicy,
    pub steps: bool,
}

impl Graphs {
    /// Read `job.sequences`, emitting `request.created` and `request.saving`
    /// in the request span where the graph is created or saved.
    pub(super) fn read(
        &self,
        job: ReadJob,
    ) -> Result<ReadReport, ApiError> {
        let ReadJob {
            graph,
            sequences,
            target,
            save,
            steps,
        } = job;
        let create = matches!(target, Target::Named { create: true });
        let found = match target {
            Target::Created(slot) => Ok(slot),
            Target::Named { .. } => self.loaded(&graph, OpenMode::Exclusive),
        };
        let slot = match (found, create) {
            (Err(ApiError::GraphNotFound { .. }), true) => {
                let slot = self.create(&graph, false)?;
                emit!(deferred: RequestCreated {});
                slot
            },
            (found, _) => found?,
        };
        let name = slot.location.name.clone();

        let mut open = self.write_access(&slot)?;
        let before = slot.graph.read().vertex_count();
        let mut meta = open.meta.clone();
        let outcome = ops::read::read(&slot.graph, &mut meta, sequences, steps);
        open.meta = meta;
        let (after, generation) = {
            let graph = slot.graph.read();
            (graph.vertex_count(), graph.generation().base)
        };
        if !outcome.inputs.is_empty() {
            open.mark_dirty();
            slot.publish(&open);
            emit!(GraphChanged {
                graph: name.clone(),
                path: slot.location.path.to_str().map(str::to_owned),
                generation,
                vertex_count: after,
                new_inputs: serde_json::to_string(&outcome.inputs.iter().map(|input| input.id).collect::<Vec<_>>())
                    .expect("serializable input IDs"),
            });
        }
        let saved = if open.is_dirty() && self.should_save(save) {
            emit!(deferred: RequestSaving {});
            let report = open.save()?;
            slot.publish(&open);
            emit!(GraphSaved {
                graph: name.clone(),
                path: slot.location.path.to_str().map(str::to_owned),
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
