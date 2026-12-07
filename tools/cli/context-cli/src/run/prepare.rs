use std::io::Read;

use clap::ArgMatches;
use context_api::{
    Command,
    types::{
        ExportFormat,
        Gate,
        Limits,
        SavePolicy,
        VertexRef,
    },
};

use super::inputs::{
    import_data,
    read_inputs,
};
use crate::{
    args::{
        CliCommand,
        ExportFormatArg,
        OutputFormat,
    },
    error::CliError,
    input,
};

/// What to do with a successful result besides printing it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Post {
    None,
    Search {
        fail_if_missing: bool,
    },
    Show {
        output: Option<std::path::PathBuf>,
        fenced: bool,
    },
    Export {
        output: Option<std::path::PathBuf>,
    },
    Validate,
}

#[derive(Debug)]
pub(crate) struct Prepared {
    pub(crate) command: Command,
    pub(crate) post: Post,
    /// Bytes of read input (progress for large reads).
    pub(crate) input_bytes: usize,
}

/// Build the API command of the CLI command (`format`: the effective
/// output format).
pub(crate) fn prepare(
    command: &CliCommand,
    format: OutputFormat,
    sub: Option<&ArgMatches>,
    stdin: &mut dyn Read,
    stdin_tty: bool,
) -> Result<Prepared, CliError> {
    let simple = |command| Prepared {
        command,
        post: Post::None,
        input_bytes: 0,
    };
    Ok(match command {
        CliCommand::New(a) => simple(Command::New {
            graph: a.graph.clone(),
            overwrite: a.force,
        }),
        CliCommand::Create(a) => {
            let inputs = read_inputs(&a.input, sub, stdin, stdin_tty, false)?;
            let input_bytes = input::total_bytes(&inputs);
            Prepared {
                command: Command::Create {
                    graph: a.graph.clone(),
                    inputs,
                    split: a.input.split.into(),
                    overwrite: a.force,
                },
                post: Post::None,
                input_bytes,
            }
        },
        CliCommand::Read(a) => {
            let inputs = read_inputs(&a.input, sub, stdin, stdin_tty, true)?;
            let input_bytes = input::total_bytes(&inputs);
            Prepared {
                command: Command::Read {
                    graph: a.graph.clone(),
                    inputs,
                    split: a.input.split.into(),
                    create: a.create,
                    save: SavePolicy::Auto,
                    steps: a.steps,
                },
                post: Post::None,
                input_bytes,
            }
        },
        CliCommand::Search(a) => Prepared {
            command: Command::Search {
                graph: a.graph.clone(),
                query: a.query.clone(),
                view: a.view.into(),
                limits: Limits {
                    limit: a.limit,
                    label_width: a.label_width,
                    ..Limits::default()
                },
            },
            post: Post::Search {
                fail_if_missing: a.fail_if_missing,
            },
            input_bytes: 0,
        },
        CliCommand::Show(a) => {
            let (show_format, fenced) = a.resolved_format();
            Prepared {
                command: Command::Render {
                    graph: a.graph.clone(),
                    format: show_format.into(),
                    root: a.root.as_deref().map(VertexRef::parse),
                    depth: a.depth,
                    gate: Gate {
                        max_vertices: a.max_vertices,
                        max_label_chars: None,
                        force: a.force,
                    },
                    limits: Limits {
                        label_width: a.label_width,
                        ..Limits::default()
                    },
                },
                post: Post::Show {
                    output: a.output.clone(),
                    fenced,
                },
                input_bytes: 0,
            }
        },
        CliCommand::Vertex(a) => simple(Command::Vertex {
            graph: a.graph.clone(),
            vertex: VertexRef::parse(&a.vertex),
            limits: Limits {
                limit: a.limit,
                label_width: a.label_width,
                span: a.span,
                ..Limits::default()
            },
        }),
        CliCommand::Inputs(a) => simple(Command::Inputs {
            graph: a.graph.clone(),
            limits: Limits {
                limit: a.limit,
                label_width: a.label_width,
                ..Limits::default()
            },
        }),
        CliCommand::Info(a) => simple(Command::Info {
            graph: a.graph.clone(),
        }),
        CliCommand::Validate(a) => Prepared {
            command: Command::Validate {
                graph: a.graph.clone(),
            },
            post: Post::Validate,
            input_bytes: 0,
        },
        CliCommand::Export(a) => {
            if a.format == ExportFormatArg::Native
                && a.output.is_none()
                && format == OutputFormat::Text
            {
                return Err(CliError::usage("native export is binary and is not written to stdout")
                    .with_hint("pass -o FILE, or --format json before the command for the base64 envelope"));
            }
            Prepared {
                command: Command::Export {
                    graph: a.graph.clone(),
                    format: match a.format {
                        ExportFormatArg::V3 => ExportFormat::InterchangeV3,
                        ExportFormatArg::Native => ExportFormat::Native,
                    },
                    gate: Gate {
                        force: a.force,
                        ..Gate::default()
                    },
                },
                post: Post::Export {
                    output: a.output.clone(),
                },
                input_bytes: 0,
            }
        },
        CliCommand::Import(a) => simple(Command::Import {
            graph: a.graph.clone(),
            data: import_data(&a.file)?,
            overwrite: a.force,
        }),
        CliCommand::List(_) => simple(Command::List),
        CliCommand::Delete(a) => simple(Command::Delete {
            graph: a.graph.clone(),
        }),
    })
}
