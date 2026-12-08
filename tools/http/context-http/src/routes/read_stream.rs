//! The framed body of `POST /v1/graphs/{g}/read` ([`context_api::framed`]):
//! all inputs of one read in one request. The header is checked before the
//! body is read (every input at most `max_body` bytes, else `413`); then
//! all inputs together at most `max_read_total`, else `413`); then
//! the inputs are streamed, each exactly as long as the header says, valid
//! UTF-8 with the stated chars, and nothing after the last one.

use axum::body::{
    Body,
    Bytes,
};
use context_api::{
    framed::{
        InputsHeader,
        MAX_FRAMED_HEADER,
        MAX_FRAMED_INPUTS,
    },
    types::Input,
    Command,
    Request,
};
use futures_util::{
    Stream,
    StreamExt,
};

use super::reply::{
    bad_request,
    too_large,
    too_large_total,
    utf8_text,
    Rejected,
};

/// Initial capacity of an input's buffer at most; it grows with the data
/// that arrives, not with the header's claim.
const INITIAL_CAPACITY: usize = 1 << 20;

/// The chunks of a request body.
struct Chunks<S> {
    stream: S,
    /// Received and not yet consumed.
    pending: Bytes,
}

impl<S, E> Chunks<S>
where
    S: Stream<Item = Result<Bytes, E>> + Unpin,
    E: std::fmt::Display,
{
    /// The next non-empty chunk, `None` at the end of the body.
    async fn next(&mut self) -> Result<Option<Bytes>, Rejected> {
        if !self.pending.is_empty() {
            return Ok(Some(std::mem::take(&mut self.pending)));
        }
        while let Some(chunk) = self.stream.next().await {
            let chunk = chunk.map_err(|err| bad_request(format!("cannot read the request body: {err}")))?;
            if !chunk.is_empty() {
                return Ok(Some(chunk));
            }
        }
        Ok(None)
    }

    /// The header line, at most [`MAX_FRAMED_HEADER`] bytes before its
    /// `\n`.
    async fn header(&mut self) -> Result<InputsHeader, Rejected> {
        let mut line = Vec::new();
        loop {
            let Some(mut chunk) = self.next().await? else {
                return Err(bad_request("the framed body ended before the end of its header line"));
            };
            let end = chunk.iter().position(|&byte| byte == b'\n');
            let take = end.unwrap_or(chunk.len());
            if line.len() + take > MAX_FRAMED_HEADER {
                return Err(bad_request(format!(
                    "the header line of the framed body is longer than {MAX_FRAMED_HEADER} bytes"
                )));
            }
            line.extend_from_slice(&chunk.split_to(take));
            if end.is_some() {
                self.pending = chunk.slice(1..);
                break;
            }
        }
        serde_json::from_slice(&line).map_err(|err| bad_request(format!("invalid header of the framed body: {err}")))
    }

    /// The next `bytes` bytes of the body.
    async fn take(
        &mut self,
        bytes: usize,
        index: usize,
    ) -> Result<Vec<u8>, Rejected> {
        let mut data = Vec::with_capacity(bytes.min(INITIAL_CAPACITY));
        while data.len() < bytes {
            let Some(mut chunk) = self.next().await? else {
                return Err(bad_request(format!(
                    "the framed body ended after {} of the {bytes} bytes of input {index}",
                    data.len()
                )));
            };
            let take = (bytes - data.len()).min(chunk.len());
            data.extend_from_slice(&chunk.split_to(take));
            self.pending = chunk;
        }
        Ok(data)
    }
}

/// The limits of a framed body.
#[derive(Clone, Copy)]
pub(super) struct Limits {
    /// Bytes of one input.
    pub(super) max_body: usize,
    /// Bytes of all inputs together.
    pub(super) max_read_total: usize,
}

/// Refuse a header with too many inputs, an input above `max_body` bytes
/// or inputs above `max_read_total` bytes together, before the body is
/// read.
fn check_header(
    header: &InputsHeader,
    limits: &Limits,
) -> Result<(), Rejected> {
    let Limits { max_body, max_read_total } = *limits;
    if header.inputs.len() > MAX_FRAMED_INPUTS {
        return Err(bad_request(format!(
            "the framed body has {} inputs; at most {MAX_FRAMED_INPUTS} are allowed",
            header.inputs.len()
        )));
    }
    for (index, input) in header.inputs.iter().enumerate() {
        if input.bytes > max_body as u64 {
            return Err(too_large(
                format!("input {index} has {} bytes, more than the limit of {max_body}", input.bytes),
                max_body,
            ));
        }
    }
    let total = header.inputs.iter().try_fold(0u64, |total, input| total.checked_add(input.bytes));
    if total.is_none_or(|total| total > max_read_total as u64) {
        return Err(too_large_total(
            format!("the inputs have more than the limit of {max_read_total} bytes together"),
            max_read_total,
        ));
    }
    Ok(())
}

/// The `read` of `graph` carried by a framed `body`.
pub(super) async fn framed_request(
    graph: String,
    body: Body,
    limits: Limits,
) -> Result<Request, Rejected> {
    let mut chunks = Chunks {
        stream: body.into_data_stream(),
        pending: Bytes::new(),
    };
    let header = chunks.header().await?;
    check_header(&header, &limits)?;
    let mut inputs = Vec::with_capacity(header.inputs.len());
    for (index, framed) in header.inputs.into_iter().enumerate() {
        // At most `max_body`, checked above.
        let data = chunks.take(framed.bytes as usize, index).await?;
        let text = utf8_text(data, &format!("input {index}"))?;
        let chars = text.chars().count() as u64;
        if chars != framed.chars {
            return Err(bad_request(format!(
                "input {index} has {chars} chars, the header says {}",
                framed.chars
            )));
        }
        inputs.push(Input::Text {
            text,
            label: framed.label,
        });
    }
    if chunks.next().await?.is_some() {
        return Err(bad_request("the framed body has bytes after its last input"));
    }
    Ok(Request {
        id: header.id,
        command: Command::Read {
            graph,
            inputs,
            split: header.split,
            create: header.create,
            save: header.save,
            steps: false,
        },
    })
}
