//! Roots of finished sequences of running reads, by graph file.

use std::{
    collections::HashMap,
    sync::Arc,
    path::{
        Path,
        PathBuf,
    },
};

/// Reads the pending inputs of the running reads. A query calls it while it
/// holds the graph, so every root in the graph it sees is in the result or
/// recorded in the metadata it reads afterwards.
pub type PendingSource = Arc<dyn Fn() -> PendingInputs + Send + Sync>;

/// Vertices a running read committed but has not recorded as inputs yet.
/// The host snapshots them for a query on the same graph; retention treats
/// them as inputs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PendingInputs(HashMap<PathBuf, Vec<usize>>);

impl PendingInputs {
    pub fn none() -> PendingSource {
        Arc::new(Self::default)
    }

    pub fn insert(
        &mut self,
        graph: PathBuf,
        tokens: Vec<usize>,
    ) {
        if !tokens.is_empty() {
            self.0.entry(graph).or_default().extend(tokens);
        }
    }

    pub fn of(
        &self,
        graph: &Path,
    ) -> &[usize] {
        self.0.get(graph).map_or(&[], Vec::as_slice)
    }
}
