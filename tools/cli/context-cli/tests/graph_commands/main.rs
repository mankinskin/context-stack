//! `new`, `create`, `read`, `inputs`, `info`, locks and exit codes.

#[path = "../common/mod.rs"]
mod common;

mod errors;
mod graphs;
mod reading;
mod vertices;

use std::fs;

use common::Store;
use context_api::{
    Command,
    CommandResult,
    types::{
        Input,
        SavePolicy,
        Split,
    },
};
use context_daemon::{
    Session,
    SessionConfig,
    store::{
        GraphStore,
        OpenMode,
    },
};
use context_trace::positioned::diff;
use predicates::prelude::*;

fn input_labels(
    store: &Store,
    graph: &str,
) -> Vec<String> {
    match store.ok(&["inputs", graph]) {
        CommandResult::Inputs(list) =>
            list.items.into_iter().map(|i| i.label).collect(),
        other => panic!("{other:?}"),
    }
}
