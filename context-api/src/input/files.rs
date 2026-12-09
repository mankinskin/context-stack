//! Reading files into text inputs.

use std::{
    fs,
    path::Path,
};

use crate::{
    error::ApiError,
    types::Input,
};

/// A file's text, UTF-8 checked and labelled; no root check (the CLI reads
/// what the user names).
pub fn read_text(
    path: &Path,
    label: &str,
) -> Result<Input, ApiError> {
    let bytes = fs::read(path).map_err(|e| {
        let message = format!("cannot read '{}': {e}", path.display());
        ApiError::Io(std::io::Error::new(e.kind(), message))
    })?;
    let text = String::from_utf8(bytes).map_err(|_| {
        ApiError::InvalidInput(format!("'{label}' is not valid UTF-8"))
    })?;
    Ok(Input::Text {
        text,
        label: Some(label.to_string()),
    })
}

/// Replace every `Input::File` by its text, labelled with the path. Files
/// must lie below `root` once both are canonicalized (symlinks and `..`
/// resolved); `None` refuses all files. Nothing is read from anywhere else.
pub fn resolve_files(
    inputs: Vec<Input>,
    root: Option<&Path>,
) -> Result<Vec<Input>, ApiError> {
    inputs
        .into_iter()
        .map(|input| match input {
            Input::File { path } => {
                let full = inside_root(&path, root)?;
                read_text(&full, &path)
            },
            text => Ok(text),
        })
        .collect()
}

fn inside_root(
    path: &str,
    root: Option<&Path>,
) -> Result<std::path::PathBuf, ApiError> {
    let Some(root) = root else {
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
    Ok(full)
}
