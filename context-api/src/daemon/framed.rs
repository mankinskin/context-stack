//! The framed body of `POST /v1/graphs/{g}/read` that carries all inputs
//! of one read (protocol 1, additive): `Content-Type:`
//! [`INPUTS_CONTENT_TYPE`], one line of [`InputsHeader`] JSON ended by
//! `\n`, then the raw UTF-8 bytes of the inputs in order, each exactly as
//! long as its [`FramedInput::bytes`] and nothing after the last one.

use serde::{
    Deserialize,
    Serialize,
};

use crate::{
    Command,
    types::{
        Input,
        SavePolicy,
        Split,
    },
};

/// Content type of a framed read body.
pub const INPUTS_CONTENT_TYPE: &str = "application/x-context-inputs";

/// Longest header line (bytes, without its `\n`).
pub const MAX_FRAMED_HEADER: usize = 1 << 20;

/// Most inputs of one framed body.
pub const MAX_FRAMED_INPUTS: usize = 10_000;

/// The header line of a framed read body: the options of the read and the
/// sizes of its inputs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputsHeader {
    /// Tags the request: its progress events and the response carry it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    #[serde(default)]
    pub split: Split,
    #[serde(default)]
    pub create: bool,
    #[serde(default)]
    pub save: SavePolicy,
    pub inputs: Vec<FramedInput>,
}

/// One input of a framed body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FramedInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Chars of the input's text.
    pub chars: u64,
    /// Bytes of the input's text in the body.
    pub bytes: u64,
}

impl InputsHeader {
    /// The header of a `read` of texts (no steps) tagged `id`, and its
    /// texts in order; `None` for any other command.
    pub fn of_read(
        id: Option<u64>,
        command: &Command,
    ) -> Option<(Self, Vec<&str>)> {
        let Command::Read {
            inputs,
            split,
            create,
            save,
            steps: false,
            ..
        } = command
        else {
            return None;
        };
        let mut framed = Vec::with_capacity(inputs.len());
        let mut texts = Vec::with_capacity(inputs.len());
        for input in inputs {
            let Input::Text {
                text,
                label,
            } = input
            else {
                return None;
            };
            framed.push(FramedInput {
                label: label.clone(),
                chars: text.chars().count() as u64,
                bytes: text.len() as u64,
            });
            texts.push(text.as_str());
        }
        let header = Self {
            id,
            split: *split,
            create: *create,
            save: *save,
            inputs: framed,
        };
        Some((header, texts))
    }

    /// The header line with its `\n`.
    pub fn to_line(&self) -> Vec<u8> {
        let mut line = serde_json::to_vec(self).expect("the header encodes");
        line.push(b'\n');
        line
    }
}
