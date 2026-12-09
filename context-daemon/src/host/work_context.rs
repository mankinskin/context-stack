use std::{
    fs,
    io::ErrorKind,
};

use super::{
    Inner,
    state::GraphKey,
};
use crate::work::WorkContext;
use context_api::error::ApiError;

impl Inner {
    pub(super) fn work_context(
        &self,
        key: &GraphKey,
    ) -> Result<WorkContext, ApiError> {
        let graph_loaded = self.graphs.is_open(&key.location)
            || self.lock().access.get(&key.location.path).is_some_and(|graph| graph.loaded);
        let graph_bytes = graph_bytes(key)?;
        Ok(WorkContext {
            graph_loaded,
            graph_bytes,
            save_on_write: self.graphs.saves_on_write(),
        })
    }
}

pub(super) fn graph_bytes(key: &GraphKey) -> Result<Option<u64>, ApiError> {
    match fs::metadata(&key.location.path) {
        Ok(metadata) => Ok(Some(metadata.len())),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}
