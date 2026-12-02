//! `validate` on graphs built by `create`.

use context_api::{
    Command,
    CommandResult,
};
use context_trace::positioned::fixtures::fixture_snapshots;

use crate::{
    common::*,
    corpora::random_corpora,
};

fn corpora() -> Vec<Vec<String>> {
    let mut corpora: Vec<Vec<String>> = fixture_snapshots()
        .into_iter()
        .map(|(_, fixture)| fixture.corpus)
        .step_by(4)
        .collect();
    corpora.extend(random_corpora(0x5eed_0003, 20));
    corpora
}

#[test]
fn created_graphs_validate() {
    let env = Env::new();
    let mut failures = Failures::default();
    for (i, corpus) in corpora().iter().enumerate() {
        let graph = format!("c{i}");
        create(&env.session, &graph, corpus);
        match exec(&env.session, Command::Validate { graph: graph.clone() }) {
            CommandResult::Validation(report) => failures.check(
                report.valid && report.errors.is_empty() && report.retention_violations.is_empty(),
                || format!("{corpus:?}: {report:?}"),
            ),
            other => panic!("validate: {other:?}"),
        }
    }
    failures.assert_none("validate");
}
