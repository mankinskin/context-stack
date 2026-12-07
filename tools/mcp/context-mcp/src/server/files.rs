//! Reading `files` inputs under `--allow-fs`.

use std::{
    fs,
    path::{
        Path,
        PathBuf,
    },
};

use context_api::{
    ApiError,
    Command,
    ErrorKind,
    ErrorResponse,
    Outcome,
    Response,
    types::Input,
};

use super::{
    ContextServer,
    results::error_text,
};

impl ContextServer {
    /// `files` inputs become text inputs, read here under `--allow-fs` (the
    /// daemon has no file access of its own, and a daemon started by
    /// another client would apply that client's).
    pub(super) async fn with_file_texts(
        &self,
        command: Command,
    ) -> Result<Command, Box<Response>> {
        let has_files = match &command {
            Command::Read { inputs, .. } | Command::Create { inputs, .. } =>
                inputs.iter().any(|input| matches!(input, Input::File { .. })),
            _ => false,
        };
        if !has_files {
            return Ok(command);
        }
        let allow_fs = self.config.allow_fs.clone();
        tokio::task::spawn_blocking(move || read_files(command, allow_fs))
            .await
            .unwrap_or_else(|err| {
                Err(error_text(
                    ErrorKind::Internal,
                    format!("reading files failed: {err}"),
                ))
            })
            .map_err(|error| {
                Box::new(Response {
                    id: None,
                    outcome: Outcome::Error(error),
                })
            })
    }

    /// `files` inputs: relative paths resolve below `--allow-fs`.
    pub(super) fn file_input(
        &self,
        path: String,
    ) -> Input {
        let path = match &self.config.allow_fs {
            Some(root) if Path::new(&path).is_relative() =>
                root.join(&path).to_string_lossy().into_owned(),
            _ => path,
        };
        Input::File { path }
    }
}

/// Replace the `Input::File`s of a reading command by their text, labelled
/// with the path. Files must lie below `allow_fs`; nothing is read from
/// anywhere else.
fn read_files(
    mut command: Command,
    allow_fs: Option<PathBuf>,
) -> Result<Command, ErrorResponse> {
    let (Command::Read { inputs, .. } | Command::Create { inputs, .. }) =
        &mut command
    else {
        return Ok(command);
    };
    for input in inputs.iter_mut() {
        if let Input::File { path } = input {
            let text = read_file(path, allow_fs.as_deref())
                .map_err(|err| ErrorResponse::from(&err))?;
            *input = Input::Text {
                text,
                label: Some(std::mem::take(path)),
            };
        }
    }
    Ok(command)
}

fn read_file(
    path: &str,
    allow_fs: Option<&Path>,
) -> Result<String, ApiError> {
    let Some(root) = allow_fs else {
        return Err(ApiError::FileAccess(format!(
            "file inputs are disabled; '{path}' was not read"
        )));
    };
    let root = root.canonicalize()?;
    let full = Path::new(path).canonicalize().map_err(|e| {
        ApiError::InvalidInput(format!("cannot read '{path}': {e}"))
    })?;
    if !full.starts_with(&root) {
        return Err(ApiError::FileAccess(format!(
            "'{path}' is outside the allowed directory {}",
            root.display()
        )));
    }
    let bytes = fs::read(&full)?;
    String::from_utf8(bytes).map_err(|_| {
        ApiError::InvalidInput(format!("'{path}' is not valid UTF-8"))
    })
}

pub(super) fn text_inputs(texts: Vec<String>) -> impl Iterator<Item = Input> {
    texts
        .into_iter()
        .map(|text| Input::Text { text, label: None })
}
