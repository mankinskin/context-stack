//! Inputs of `read` and `create`: clients turn files into texts
//! ([`resolve_files`], [`read_text`]); the daemon admits only texts,
//! normalizes the command once ([`normalize`]) and splits them
//! ([`split`]) into the sequences the reader takes.

mod files;
pub mod split;
#[cfg(test)]
mod tests;

pub use files::{
    read_text,
    resolve_files,
};

use crate::{
    command::Command,
    error::ApiError,
    types::{
        Input,
        Split,
    },
};

/// One sequence for the reader: a label for the input log and its text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sequence {
    pub label: String,
    pub text: String,
}

impl Sequence {
    pub fn into_input(self) -> Input {
        Input::Text {
            text: self.text,
            label: Some(self.label),
        }
    }
}

/// Split text inputs into sequences (`name:line` labels). Empty sequences
/// are kept only for `Split::None` (the reader reports them as skipped).
/// `Input::File` is `InvalidInput`: clients resolve files.
pub fn split(
    inputs: Vec<Input>,
    split: Split,
) -> Result<Vec<Sequence>, ApiError> {
    let mut sequences = Vec::new();
    for input in inputs {
        match input {
            Input::Text { text, label } => {
                let label = label.unwrap_or_else(|| "<text>".into());
                split::split_each(&label, &text, split, |label, text, _| {
                    sequences.push(Sequence {
                        label,
                        text: text.to_string(),
                    })
                });
            },
            Input::File { path } =>
                return Err(ApiError::InvalidInput(format!(
                    "file input '{path}' must be resolved by the client"
                ))),
        }
    }
    Ok(sequences)
}

/// The canonical form of `read` and `create`: one `Input::Text` per
/// sequence and `split: None`. Other commands pass unchanged, and
/// `split(normalize(c))` equals `split(c)`.
pub fn normalize(command: Command) -> Result<Command, ApiError> {
    match command {
        Command::Read {
            graph,
            inputs,
            split: by,
            create,
            save,
            steps,
        } => Ok(Command::Read {
            graph,
            inputs: canonical(inputs, by)?,
            split: Split::None,
            create,
            save,
            steps,
        }),
        Command::Create {
            graph,
            inputs,
            split: by,
            overwrite,
        } => Ok(Command::Create {
            graph,
            inputs: canonical(inputs, by)?,
            split: Split::None,
            overwrite,
        }),
        other => Ok(other),
    }
}

fn canonical(
    inputs: Vec<Input>,
    by: Split,
) -> Result<Vec<Input>, ApiError> {
    Ok(split(inputs, by)?
        .into_iter()
        .map(Sequence::into_input)
        .collect())
}
