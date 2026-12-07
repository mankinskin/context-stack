use std::{
    fs,
    io::Read,
    path::Path,
};

use base64::Engine as _;
use clap::ArgMatches;
use context_api::types::ImportData;

use crate::{
    args::InputArgs,
    error::CliError,
    input,
};

/// Native `.ctx` files start with this magic.
const NATIVE_MAGIC: &[u8; 4] = b"CTXG";

pub(super) fn read_inputs(
    args: &InputArgs,
    sub: Option<&ArgMatches>,
    stdin: &mut dyn Read,
    stdin_tty: bool,
    required: bool,
) -> Result<Vec<context_api::types::Input>, CliError> {
    let sources = input::with_implicit_stdin(args.sources(sub), stdin_tty);
    if sources.is_empty() && required {
        return Err(CliError::usage("no INPUT given").with_hint(
            "pass text arguments, -f FILE, or pipe text into stdin ('-')",
        ));
    }
    input::resolve(&sources, &args.options(), stdin)
}

/// Native `.ctx` bytes (by magic) or a v3 interchange JSON document.
pub(super) fn import_data(path: &Path) -> Result<ImportData, CliError> {
    let bytes = fs::read(path).map_err(|e| {
        CliError::io(format!("cannot read '{}': {e}", path.display()))
    })?;
    if bytes.starts_with(NATIVE_MAGIC) {
        return Ok(ImportData::Native {
            base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
        });
    }
    let document = String::from_utf8(bytes).map_err(|_| {
        CliError::io(format!(
            "'{}' is neither a native .ctx file nor UTF-8 JSON",
            path.display()
        ))
    })?;
    Ok(ImportData::InterchangeV3 { document })
}
