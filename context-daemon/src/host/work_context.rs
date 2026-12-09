use std::{
    fs,
    io::ErrorKind,
};

use super::{
    Inner,
    state::GraphKey,
};
use crate::{
    ops::read::file_input_size,
    session::SaveMode,
    work::WorkContext,
};
use context_api::{
    command::Command,
    error::ApiError,
};

impl Inner {
    pub(super) fn work_context(
        &self,
        key: &GraphKey,
        command: &Command,
    ) -> Result<WorkContext, ApiError> {
        let graph_loaded = self.session.is_open(&key.location)
            || self.lock().graphs.get(&key.location.path).is_some_and(|graph| graph.loaded);
        let graph_bytes = graph_bytes(key)?;
        let config = self.session.config();
        let file_input_sizes = input_file_sizes(command, config.allow_fs.as_deref())?;
        Ok(WorkContext {
            graph_loaded,
            graph_bytes,
            file_input_sizes,
            save_on_write: config.save == SaveMode::OnWrite,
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

fn input_file_sizes(
    command: &Command,
    allowed: Option<&std::path::Path>,
) -> Result<Vec<u64>, ApiError> {
    let inputs = match command {
        Command::Read { inputs, .. } | Command::Create { inputs, .. } => inputs,
        _ => return Ok(Vec::new()),
    };
    inputs
        .iter()
        .filter_map(|input| match input {
            context_api::types::Input::File { path } => Some(path),
            _ => None,
        })
        .map(|path| file_input_size(path, allowed))
        .collect()
}
