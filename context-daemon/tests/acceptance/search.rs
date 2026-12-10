//! Plan 1.8 test 3, search completeness: the outcome is consistent with a
//! brute-force scan of the input texts (not found / partial exactly when no
//! input contains the query); and the `parents` view (plan 1.8 test 4).

use std::collections::{
    BTreeMap,
    BTreeSet,
};

use context_api::types::*;
use context_daemon::Graphs;
use context_trace::positioned::fixtures::fixture_snapshots;

use crate::{
    common::*,
    corpora::random_corpora,
};

#[test]
fn outcomes_agree_with_brute_force_for_every_substring_and_non_substring() {
    let env = Env::with(|config| config.keep_open = true);
    let mut failures = Failures::default();
    let mut checked = 0;
    let corpora = fixture_snapshots()
        .into_iter()
        .filter(|(name, _)| {
            matches!(
                name.as_str(),
                "repeat_ababab"
                    | "complex_overlap"
                    | "multiple_overlaps"
                    | "deep_chains"
            )
        })
        .map(|(_, fixture)| fixture.corpus)
        .collect::<Vec<_>>();
    assert_eq!(corpora.len(), 4, "selected search fixtures");
    for (i, corpus) in corpora.iter().enumerate() {
        let graph = format!("c{i}");
        create(&env.session, &graph, corpus);
        let case = Case::new(&env.session, &graph, corpus);
        for query in queries(corpus) {
            for error in case.check(&query) {
                failures.check(false, || format!("{corpus:?} / {query:?}: {error}"));
            }
            checked += 1;
        }
    }
    assert!(checked > 500, "only {checked} queries");
    failures.assert_none("search completeness");
}

#[test]
fn empty_query_is_not_found_without_unknown_chars() {
    let env = Env::new();
    create(&env.session, "g", &strings(&["abc"]));
    let result = search(&env.session, "g", "", SearchView::Summary, Limits::default());
    assert_eq!(
        result.outcome,
        SearchOutcome::NotFound {
            unknown_chars: vec![]
        }
    );
}

#[test]
fn parents_are_the_compositions_containing_the_vertex() {
    let mut corpora = vec![
        strings(&["abab", "babab", "aabba"]),
        strings(&["abcabc", "bcab", "cabca"]),
        strings(&["aaaa", "aaa"]),
    ];
    corpora.extend(random_corpora(0x5eed_0002, 40));
    let env = Env::with(|config| config.keep_open = true);
    let mut failures = Failures::default();
    for (i, corpus) in corpora.iter().enumerate() {
        let graph = format!("c{i}");
        create(&env.session, &graph, corpus);
        let vertices = export(&env.session, &graph).graph.vertices;
        for query in vertices.keys() {
            let mut expected: BTreeMap<String, Vec<usize>> = BTreeMap::new();
            for (owner, cover) in &vertices {
                for (offset, child) in cover {
                    if child == query {
                        expected.entry(owner.clone()).or_default().push(*offset);
                    }
                }
            }
            let result = search(&env.session, &graph, query, SearchView::Parents, unlimited());
            let at = |what: String| format!("{corpus:?} / {query:?}: {what}");
            let Some(parents) = result.parents else {
                failures.check(false, || at("no parent list".into()));
                continue;
            };
            let mut reported = BTreeMap::new();
            for parent in &parents {
                failures.check(!parent.parent.label_truncated, || at("truncated label".into()));
                if reported.insert(parent.parent.label.clone(), parent.offsets.clone()).is_some() {
                    failures.check(false, || at(format!("duplicate parent {:?}", parent.parent)));
                }
            }
            failures.check(reported == expected, || {
                at(format!("parents {reported:?}, expected {expected:?}"))
            });
        }
    }
    failures.assert_none("parents");
}

/// Every distinct substring, every right extension of one by a char of
/// `{a, b, c}` that is not a substring, every string over `{a, b, c}` up to
/// length 3, and queries with the unknown char `z`.
fn queries(corpus: &[String]) -> BTreeSet<String> {
    let subs = substrings(corpus);
    let mut queries = subs.clone();
    for sub in &subs {
        for c in ['a', 'b', 'c'] {
            queries.insert(format!("{sub}{c}"));
        }
    }
    queries.extend(crate::corpora::strings(&['a', 'b', 'c'], 3));
    for q in ["z", "zz", "az", "za", "aza"] {
        queries.insert(q.to_string());
    }
    if let Some(longest) = subs.iter().max_by_key(|s| s.len()) {
        queries.insert(format!("{longest}z"));
    }
    queries
}

/// A graph read from `corpus`, with its vertex set.
struct Case<'a> {
    session: &'a Graphs,
    graph: &'a str,
    texts: Vec<Vec<char>>,
    vertices: BTreeSet<String>,
}

impl<'a> Case<'a> {
    fn new(
        session: &'a Graphs,
        graph: &'a str,
        corpus: &[String],
    ) -> Self {
        assert_eq!(inputs(session, graph).len(), corpus.len(), "{graph}: one input per text");
        Self {
            session,
            graph,
            texts: corpus.iter().map(|t| t.chars().collect()).collect(),
            vertices: export(session, graph).graph.vertices.into_keys().collect(),
        }
    }

    fn occurs(
        &self,
        query: &str,
    ) -> bool {
        self.texts
            .iter()
            .any(|t| !brute_offsets(&t.iter().collect::<String>(), query).is_empty())
    }

    /// Violations of the contract by the search for `query`.
    fn check(
        &self,
        query: &str,
    ) -> Vec<String> {
        let mut errors = Vec::new();
        let result = search(self.session, self.graph, query, SearchView::Summary, unlimited());
        let q: Vec<char> = query.chars().collect();
        if result.query != query {
            errors.push(format!("result.query = {:?}", result.query));
        }

        let known: BTreeSet<char> = self.texts.iter().flatten().copied().collect();
        let unknown: BTreeSet<char> = q.iter().copied().filter(|c| !known.contains(c)).collect();
        let mut expected = BTreeSet::new();
        for (pos, text) in self.texts.iter().enumerate() {
            for offset in brute_offsets(&text.iter().collect::<String>(), query) {
                expected.insert((pos, offset));
            }
        }

        match &result.outcome {
            SearchOutcome::NotFound { unknown_chars } => {
                let reported: BTreeSet<char> = unknown_chars.iter().copied().collect();
                if unknown.is_empty() || reported != unknown {
                    errors.push(format!("not_found with {unknown_chars:?}, unknown {unknown:?}"));
                }
            },
            _ if !unknown.is_empty() => {
                errors.push(format!("unknown chars {unknown:?}, outcome {:?}", result.outcome))
            },
            SearchOutcome::Partial {
                host,
                span,
                matched_chars,
                query_chars,
            } => {
                if !expected.is_empty() {
                    errors.push("partial, but the query occurs".into());
                }
                // Plan 1.5: the longest matched query prefix.
                let longest = (1..=q.len())
                    .rev()
                    .find(|&n| self.occurs(&q[..n].iter().collect::<String>()))
                    .unwrap_or(0);
                if *query_chars != q.len() || *matched_chars != longest {
                    errors.push(format!(
                        "partial {matched_chars}/{query_chars}, expected {longest}/{}",
                        q.len()
                    ));
                }
                check_span(&mut errors, host, span, &q[..(*matched_chars).min(q.len())]);
            },
            SearchOutcome::Vertex { token } => {
                if expected.is_empty() {
                    errors.push("vertex, but the query occurs in no input".into());
                }
                if !self.vertices.contains(query) {
                    errors.push("vertex outcome for a non-vertex".into());
                }
                if token.label != query || token.width != q.len() {
                    errors.push(format!("vertex token {token:?}"));
                }
            },
            SearchOutcome::InHost { host, span } => {
                if expected.is_empty() {
                    errors.push("in_host, but the query occurs in no input".into());
                }
                if self.vertices.contains(query) {
                    errors.push("in_host outcome for a vertex".into());
                }
                if host.width <= q.len() {
                    errors.push(format!("host {host:?} not wider than the query"));
                }
                check_span(&mut errors, host, span, &q);
            },
        }

        errors
    }
}

/// `span` lies in `host` and its text is `matched`.
fn check_span(
    errors: &mut Vec<String>,
    host: &TokenInfo,
    span: &Span,
    matched: &[char],
) {
    let label: Vec<char> = host.label.chars().collect();
    if host.label_truncated || label.len() != host.width {
        errors.push(format!("host label not complete: {host:?}"));
        return;
    }
    if span.start > span.end || span.end > host.width || span.end - span.start != matched.len() {
        errors.push(format!("span {span:?} in {host:?} for {} chars", matched.len()));
        return;
    }
    if label[span.start..span.end] != *matched {
        errors.push(format!("span {span:?} of {:?} is not {matched:?}", host.label));
    }
}
