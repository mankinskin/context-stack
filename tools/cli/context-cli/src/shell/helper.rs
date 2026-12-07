use std::collections::HashMap;

use clap::CommandFactory;
use context_api::DaemonMode;
use rustyline::{
    completion::Completer,
    highlight::Highlighter,
    hint::Hinter,
    validate::Validator,
};

use crate::args::ShellLine;

pub(super) const SHELL_COMMANDS: &[&str] = &[
    ":format", ":server", ":daemon", ":local", ":events", ":status", ":lease",
    ":release", ":close", ":help", ":quit", "use", "exit", "quit",
];

/// Completion of command names, shell commands and `--flags`.
pub(super) struct ShellHelper {
    commands: Vec<String>,
    flags: HashMap<String, Vec<String>>,
}

impl ShellHelper {
    pub(super) fn new() -> Self {
        let line = ShellLine::command();
        let mut commands: Vec<String> =
            SHELL_COMMANDS.iter().map(|c| c.to_string()).collect();
        let mut flags = HashMap::new();
        for sub in line.get_subcommands() {
            commands.push(sub.get_name().to_string());
            flags.insert(
                sub.get_name().to_string(),
                sub.get_arguments()
                    .filter_map(|arg| arg.get_long())
                    .map(|long| format!("--{long}"))
                    .collect(),
            );
        }
        commands.push("help".into());
        commands.sort();
        Self { commands, flags }
    }
}

impl Completer for ShellHelper {
    type Candidate = String;

    fn complete(
        &self,
        line: &str,
        pos: usize,
        _ctx: &rustyline::Context<'_>,
    ) -> rustyline::Result<(usize, Vec<String>)> {
        let before = &line[..pos];
        let start = before
            .rfind(char::is_whitespace)
            .map_or(0, |index| index + 1);
        let word = &before[start..];
        let candidates: Vec<String> =
            match before[..start].split_whitespace().next() {
                None => self.commands.clone(),
                Some(":format") => vec!["text".into(), "json".into()],
                Some(":events") => vec!["on".into(), "off".into()],
                Some(":daemon") => DaemonMode::NAMES.iter().map(|mode| mode.to_string()).collect(),
                Some(command) if word.starts_with('-') =>
                    self.flags.get(command).cloned().unwrap_or_default(),
                Some(_) => Vec::new(),
            };
        Ok((
            start,
            candidates
                .into_iter()
                .filter(|candidate| candidate.starts_with(word))
                .collect(),
        ))
    }
}

impl Hinter for ShellHelper {
    type Hint = String;
}

impl Highlighter for ShellHelper {}

impl Validator for ShellHelper {}

impl rustyline::Helper for ShellHelper {}
