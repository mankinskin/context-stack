use std::fs;

use clap::{
    CommandFactory,
    FromArgMatches,
};
use context_api::{
    Command,
    types::{
        Input,
        Split,
    },
};

use super::{
    prepare::{
        Post,
        Prepared,
        prepare,
    },
    *,
};
use crate::{
    args::TopCommand,
    error::CliError,
};

fn prepare_args(
    args: &[&str],
    stdin: &str,
) -> Result<Prepared, CliError> {
    let matches = Cli::command().try_get_matches_from(args).unwrap();
    let cli = Cli::from_arg_matches(&matches).unwrap();
    let sub = matches.subcommand().map(|(_, m)| m);
    let TopCommand::Graph(command) = &cli.command else {
        panic!("graph command expected")
    };
    prepare(
        command,
        cli.output_format(),
        sub,
        &mut stdin.as_bytes(),
        false,
    )
}

fn labels_and_texts(command: &Command) -> Vec<(String, Option<String>)> {
    let (Command::Read { inputs, .. } | Command::Create { inputs, .. }) =
        command
    else {
        panic!("{command:?}")
    };
    inputs
        .iter()
        .map(|input| match input {
            Input::Text { text, label } => (text.clone(), label.clone()),
            Input::File { .. } => panic!("file input"),
        })
        .collect()
}

#[test]
fn inputs_keep_command_line_order() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("f.txt");
    fs::write(&file, "file").unwrap();
    let file = file.to_str().unwrap();
    let prepared = prepare_args(
        &[
            "context-cli",
            "read",
            "g",
            "-f",
            file,
            "one",
            "-",
            "-t",
            "-two",
            "three",
        ],
        "stdin",
    )
    .unwrap();
    let texts: Vec<_> = labels_and_texts(&prepared.command)
        .into_iter()
        .map(|(text, _)| text)
        .collect();
    assert_eq!(texts, ["file", "one", "stdin", "-two", "three"]);
}

#[test]
fn split_is_passed_through() {
    let prepared = prepare_args(
        &["context-cli", "create", "g", "a\nb", "--split", "lines"],
        "",
    )
    .unwrap();
    assert!(matches!(
        prepared.command,
        Command::Create {
            split: Split::Lines,
            ..
        }
    ));
    let prepared = prepare_args(
        &["context-cli", "read", "g", "x", "--split", "paragraphs"],
        "",
    )
    .unwrap();
    assert!(matches!(
        prepared.command,
        Command::Read {
            split: Split::Paragraphs,
            ..
        }
    ));
}

#[test]
fn implicit_stdin_when_no_input() {
    let prepared =
        prepare_args(&["context-cli", "read", "g"], "piped").unwrap();
    assert_eq!(
        labels_and_texts(&prepared.command),
        [("piped".to_string(), Some("<stdin>".to_string()))]
    );
}

#[test]
fn show_format_from_extension() {
    let prepared =
        prepare_args(&["context-cli", "show", "g", "-o", "x.md"], "")
            .unwrap();
    assert!(matches!(prepared.post, Post::Show { fenced: true, .. }));
    assert!(matches!(
        prepared.command,
        Command::Render {
            format: context_api::types::RenderFormat::Mermaid,
            ..
        }
    ));
    let prepared =
        prepare_args(&["context-cli", "show", "g", "-o", "x.dot"], "")
            .unwrap();
    assert!(matches!(
        prepared.command,
        Command::Render {
            format: context_api::types::RenderFormat::Dot,
            ..
        }
    ));
}
