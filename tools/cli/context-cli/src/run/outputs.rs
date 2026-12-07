use std::path::Path;

use base64::Engine as _;
use context_api::{
    ApiError,
    CommandResult,
    Outcome,
    Response,
    types::{
        ExportFormat,
        SearchOutcome,
    },
};

use super::{
    prepare::Post,
    report_error,
};
use crate::{
    args::OutputFormat,
    error::{
        CliError,
        EXIT_COMMAND,
        EXIT_OK,
        exit_code,
    },
    output,
};

/// Handle the response: file outputs, printing and the exit code.
pub(crate) fn finish(
    name: &str,
    response: Response,
    post: &Post,
    format: OutputFormat,
) -> u8 {
    let result = match &response.outcome {
        Outcome::Ok(result) => result,
        Outcome::Error(error) =>
            return report_error(error, exit_code(error.kind), format),
    };
    if let Err(err) = write_outputs(result, post) {
        return report_error(&err.response, err.exit, format);
    }
    match format {
        OutputFormat::Json => output::print_json(&response),
        OutputFormat::Text => {
            let text = match (post, result) {
                (
                    Post::Show {
                        output: Some(path), ..
                    },
                    CommandResult::Render(render),
                ) => format!(
                    "wrote {} vertices, {} edges to {}",
                    render.vertices,
                    render.edges,
                    path.display()
                ),
                (
                    Post::Export { output: Some(path) },
                    CommandResult::Export(export),
                ) => format!(
                    "exported {} bytes to {}",
                    export.bytes,
                    path.display()
                ),
                _ => output::text(name, result),
            };
            if !text.is_empty() {
                println!("{text}");
            }
        },
    }
    match (post, result) {
        (
            Post::Search {
                fail_if_missing: true,
            },
            CommandResult::Search(search),
        ) if matches!(
            search.outcome,
            SearchOutcome::NotFound { .. } | SearchOutcome::Partial { .. }
        ) =>
            EXIT_COMMAND,
        (Post::Validate, CommandResult::Validation(report))
            if !report.valid =>
            EXIT_COMMAND,
        _ => EXIT_OK,
    }
}

/// Write `show -o` and `export -o` files.
fn write_outputs(
    result: &CommandResult,
    post: &Post,
) -> Result<(), CliError> {
    match (post, result) {
        (
            Post::Show {
                output: Some(path),
                fenced,
            },
            CommandResult::Render(render),
        ) => {
            let mut content = match (&render.text, &render.graph) {
                (Some(text), _) => text.clone(),
                (None, Some(graph)) => serde_json::to_string_pretty(graph)
                    .expect("render graphs serialize"),
                (None, None) => String::new(),
            };
            if *fenced {
                content = format!("```mermaid\n{}\n```", content.trim_end());
            }
            if !content.ends_with('\n') {
                content.push('\n');
            }
            write_output(path, content.as_bytes())
        },
        (
            Post::Export { output: Some(path) },
            CommandResult::Export(export),
        ) => {
            let bytes = match export.format {
                ExportFormat::Native =>
                    base64::engine::general_purpose::STANDARD
                        .decode(&export.data)
                        .map_err(|e| {
                            CliError::io(format!(
                                "invalid base64 in native export: {e}"
                            ))
                        })?,
                ExportFormat::InterchangeV3 => export.data.clone().into_bytes(),
            };
            write_output(path, &bytes)
        },
        _ => Ok(()),
    }
}

/// Writes an output file atomically; the error texts are the CLI's.
fn write_output(
    path: &Path,
    bytes: &[u8],
) -> Result<(), CliError> {
    context_api::store::file::write_atomic(path, bytes).map_err(|err| match err {
        ApiError::Io(e) => CliError::io(format!("cannot write '{}': {e}", path.display())),
        _ => CliError::invalid(format!("invalid output path '{}'", path.display())),
    })
}
