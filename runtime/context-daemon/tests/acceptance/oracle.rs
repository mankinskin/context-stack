//! Plan 1.8 test 2: selected positioned fixtures created by `Create` equal
//! the `ngrams` oracle (`parse_corpus`).

use context_trace::positioned::fixtures::fixture_snapshots;
use ngrams::{
    graph::{
        parse_corpus,
        Corpus,
        Status,
        StatusHandle,
    },
    Cancellation,
};

use crate::common::*;

#[test]
fn create_equals_the_ngrams_oracle_on_small_corpora() {
    // No skip list: the positioned reader has no known oracle deviations
    // (context-read `tests/reader_behavior.rs` and the exhaustive lane in
    // `src/tests/steps.rs` ignore none), and every corpus here was checked
    // against the reader directly (the shared positioned fixtures).
    let env = Env::new();
    let mut failures = Failures::default();
    let cases = fixture_snapshots()
        .into_iter()
        .filter(|(name, _)| {
            matches!(
                name.as_str(),
                "linear_abc"
                    | "repeat_ababab"
                    | "complex_overlap"
                    | "multiple_overlaps"
                    | "deep_chains"
                    | "deep_overlap_chain"
                    | "seam_bcd"
                    | "nested_complements"
            )
        })
        .map(|(_, fixture)| fixture.corpus)
        .collect::<Vec<_>>();
    assert_eq!(cases.len(), 8, "selected oracle fixtures");
    for (i, corpus) in cases.iter().enumerate() {
        let oracle = parse_corpus(
            Corpus::new(format!("oracle{i}"), corpus),
            StatusHandle::from(Status::new(corpus)),
            Cancellation::None,
        )
        .unwrap_or_else(|error| panic!("{corpus:?}: oracle failed: {error:?}"))
        .graph;
        let graph = format!("c{i}");
        create(&env.session, &graph, corpus);
        let exported = export(&env.session, &graph);
        failures.check(exported.graph.vertices == oracle.vertices, || {
            format!(
                "{corpus:?}:\n  api:    {:?}\n  oracle: {:?}",
                exported.graph.vertices, oracle.vertices
            )
        });
        failures.check(&exported.corpus == corpus, || {
            format!("{corpus:?}: exported corpus {:?}", exported.corpus)
        });
    }
    failures.assert_none("graph != oracle");
}
