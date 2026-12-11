use super::*;
use pretty_assertions::assert_eq;

/// Deep-chain, overlap and repetition fixtures retain the longest paths;
/// each generated query category is evenly sampled, with the full sweeps
/// kept available as ignored tests.
const FIXTURES: [&str; 10] = [
    "complex_overlap",
    "deep_chains",
    "deep_fibonacci",
    "deep_overlap_chain",
    "deep_prefix_chain",
    "deep_rotations",
    "deep_suffix_chain",
    "deep_thue_morse",
    "deep_nested_repeat",
    "multiple_overlaps",
];
const QUERIES_PER_CATEGORY: usize = 128;

fn sample_evenly<T>(
    items: impl IntoIterator<Item = T>,
    limit: usize,
) -> Vec<T>
where
    T: Clone,
{
    let items: Vec<T> = items.into_iter().collect();
    if items.len() <= limit {
        return items;
    }
    (0..limit)
        .map(|i| items[i * (items.len() - 1) / (limit - 1)].clone())
        .collect()
}

fn atom_query_sample(f: &FixtureGraph) -> [(&'static str, Vec<String>); 4] {
    atom_queries(f).map(|(category, queries)| {
        (
            category,
            sample_evenly(queries, QUERIES_PER_CATEGORY),
        )
    })
}

fn composite_query_sample(
    f: &FixtureGraph,
) -> [(&'static str, BTreeSet<(String, Vec<Token>)>); 5] {
    composite_queries(f).map(|(category, queries)| {
        (
            category,
            sample_evenly(queries, QUERIES_PER_CATEGORY)
                .into_iter()
                .collect(),
        )
    })
}

#[test]
fn atom_queries_match_brute_force() {
    check_atom_queries(false);
}

#[test]
#[ignore = "full fixture sweep; the normal gate samples every query category"]
fn atom_queries_match_brute_force_full() {
    check_atom_queries(true);
}

fn check_atom_queries(full: bool) {
    let mut counts = [0usize; 4];
    let (mut probed, mut fixtures) = (0, 0);
    let mut depth = Depth::default();
    for f in fixture_graphs() {
        if !full && !FIXTURES.contains(&f.name.as_str()) {
            continue;
        }
        let oracle = Oracle::new(&f);
        let queries = if full {
            atom_queries(&f)
        } else {
            atom_query_sample(&f)
        };
        let mut unique = 0;
        for (i, (category, queries)) in queries.into_iter().enumerate() {
            for query in &queries {
                let context = format!("{} ({category}): {query}", f.name);
                let result = f.graph.find_ancestor(query.chars());
                let stats = last_search_stats();
                counts[i] += 1;
                if query.chars().count() == 1 {
                    assert_eq!(
                        result,
                        Err(SearchError::SingleIndex(f.names[query])),
                        "{context}"
                    );
                    continue;
                }
                let response = result.unwrap_or_else(|error| panic!("{context}: {error}"));
                validate(&oracle, query, 0, &response);
                depth.record(&response, &stats);
                probed += stats.equal_width_candidates;
                unique += stats.equal_width_first_matches;
                for order in [TieOrder::Ascending, TieOrder::Descending] {
                    let other = with_tie_order(order, || f.graph.find_ancestor(query.chars()));
                    assert_eq!(other.as_ref(), Ok(&response), "{context} ({order:?})");
                }
            }
        }
        assert_eq!(unique, 0, "{}: uniqueness counter", f.name);
        fixtures += 1;
    }
    assert_eq!(fixtures, if full { fixture_graphs().len() } else { FIXTURES.len() });
    eprintln!(
        "atom queries on {fixtures} fixtures: {} substrings, {} extended, {} deep, {} random; \
         {probed} equal-width candidates probed, none matching at the first comparison",
        counts[0], counts[1], counts[2], counts[3]
    );
    depth.report("atom queries");
    depth.check(&ATOM_FLOOR);
}

#[test]
fn composite_queries_equal_atom_queries() {
    check_composite_queries(false);
}

#[test]
#[ignore = "full fixture sweep; the normal gate samples every query category"]
fn composite_queries_equal_atom_queries_full() {
    check_composite_queries(true);
}

fn check_composite_queries(full: bool) {
    let mut counts = [0usize; 5];
    let (mut searches, mut inside, mut unmatched_first) = (0, 0, 0);
    let mut depth = Depth::default();
    for f in fixture_graphs() {
        if !full && !FIXTURES.contains(&f.name.as_str()) {
            continue;
        }
        let oracle = Oracle::new(&f);
        let queries = if full {
            composite_queries(&f)
        } else {
            composite_query_sample(&f)
        };
        for (i, (category, queries)) in queries.into_iter().enumerate() {
            for (text, query) in queries {
                counts[i] += 1;
                let text = chars(&text);
                let context = format!("{} ({category}): {query:?}", f.name);
                let mut composite = f.graph.find_ancestor(query.clone());
                let mut stats = last_search_stats();
                let mut atom = f
                    .graph
                    .find_ancestor(text.iter().copied().collect::<String>().chars());
                let mut offset = 0;
                loop {
                    let context = format!("{context} at {offset}");
                    let (c, a) = match (composite, atom) {
                        (Ok(c), Ok(a)) => (c, a),
                        (Err(SearchError::SingleIndex(t)), a) => {
                            if t.width.0 == 1 {
                                assert_eq!(a, Err(SearchError::SingleIndex(t)), "{context}");
                            } else {
                                let a = a.unwrap();
                                assert_eq!(a.root_token(), t, "{context}");
                                assert!(a.query_exhausted() && a.is_entire_root(), "{context}");
                            }
                            break;
                        }
                        (c, a) => panic!("{context}: {c:?} vs {a:?}"),
                    };
                    let rest: String = text[offset..].iter().collect();
                    validate(&oracle, &rest, offset, &c);
                    depth.record(&c, &stats);
                    assert_eq!(c.path(), a.path(), "{context}: paths");
                    assert_eq!(
                        c.checkpoint_position(),
                        a.checkpoint_position(),
                        "{context}"
                    );
                    assert_eq!(cache_edges(&c, 0), cache_edges(&a, 0), "{context}: cache");
                    searches += 1;
                    unmatched_first += usize::from(
                        c.root_token().width.0 > 1
                            && c.is_entire_root()
                            && c.cache.edges().next().is_none()
                            && c.root_token() == c.query_cursor().path().query().get(0).unwrap()
                            && offset == 0,
                    );
                    if c.query_exhausted() {
                        break;
                    }
                    offset = *c.checkpoint_position();
                    inside += usize::from(!c.query_cursor().path().is_empty());
                    composite = f.graph.find_ancestor(c.query_cursor());
                    stats = last_search_stats();
                    atom = f.graph.find_ancestor(a.query_cursor());
                }
            }
        }
    }
    if !full {
        assert!(counts.iter().all(|count| *count > 0), "{counts:?}");
    }
    eprintln!(
        "composite queries: {} splits, {} mixed, {} extended, {} key pairs, {} deep cuts; \
         {searches} searches, {inside} continuations inside a query token, {unmatched_first} \
         with an unmatched composite first token",
        counts[0], counts[1], counts[2], counts[3], counts[4]
    );
    depth.report("composite queries");
    assert!(unmatched_first > 0);
    depth.check(&COMPOSITE_FLOOR);
}

#[test]
#[ignore = "full fixture sweep; the normal gate samples every query category"]
fn queue_pop_order_is_pinned_full() {
    check_queue_pop_order(true);
}

#[test]
fn queue_pop_order_is_pinned() {
    check_queue_pop_order(false);
}

fn check_queue_pop_order(full: bool) {
    let mut hash = 0xcbf2_9ce4_8422_2325;
    let (mut searches, mut pops) = (0usize, 0usize);
    for f in fixture_graphs() {
        if !full && !FIXTURES.contains(&f.name.as_str()) {
            continue;
        }
        let queries = if full {
            atom_queries(&f)
        } else {
            atom_query_sample(&f)
        };
        for (_, queries) in queries {
            for query in &queries {
                for order in [
                    TieOrder::Insertion,
                    TieOrder::Ascending,
                    TieOrder::Descending,
                ] {
                    crate::r#match::take_pop_trace();
                    let result = with_tie_order(order, || f.graph.find_ancestor(query.chars()));
                    let trace = crate::r#match::take_pop_trace();
                    searches += 1;
                    pops += trace.len();
                    fnv(
                        &mut hash,
                        format!("{trace:?}{:?}", last_search_stats()).as_bytes(),
                    );
                    fnv(
                        &mut hash,
                        format!("{:?}", result.map(|r| r.path().clone())).as_bytes(),
                    );
                }
            }
        }
    }
    eprintln!("queue order: {searches} searches, {pops} pops, digest {hash:#x}");
    if full {
        assert_eq!(
            (searches, pops, hash),
            (191_499, 785_316, 0x3478_ea47_220a_0a42)
        );
    } else {
        assert_eq!((searches, pops, hash), (13_380, 91_884, 0x81d8_8a40_77af_fce5));
    }
}

/// A continuation from a checkpoint agrees with a fresh search of the rest.
#[test]
fn chained_searches_equal_fresh_searches() {
    let (mut texts, mut chains) = (0, 0);
    for f in fixture_graphs() {
        let oracle = Oracle::new(&f);
        let pairs = f
            .corpus
            .iter()
            .flat_map(|a| f.corpus.iter().map(move |b| format!("{a}{b}")));
        let spans: Vec<String> = deep_spans(&f)
            .into_iter()
            .take(8)
            .map(|span| span.into_iter().collect())
            .collect();
        let deep: BTreeSet<String> = spans
            .iter()
            .flat_map(|a| spans.iter().map(move |b| format!("{a}{b}")))
            .collect();
        for text in f.corpus.clone().into_iter().chain(pairs).chain(deep) {
            texts += 1;
            let atoms = chars(&text);
            let mut response = f.graph.find_ancestor(text.chars()).unwrap();
            validate(&oracle, &text, 0, &response);
            while !response.query_exhausted() {
                let offset = *response.checkpoint_position();
                let rest: String = atoms[offset..].iter().collect();
                let context = format!("{}: {text} at {offset}", f.name);
                let fresh = f.graph.find_ancestor(rest.chars());
                let fresh_compared = last_search_stats().compared_positions;
                let next = f.graph.find_ancestor(response.query_cursor());
                let stats = last_search_stats();
                let (next, fresh) = match (next, fresh) {
                    (Ok(next), Ok(fresh)) => (next, fresh),
                    (next, fresh) => {
                        assert_eq!(next, fresh, "{context}");
                        assert_eq!(atoms.len() - offset, 1, "{context}");
                        break;
                    }
                };
                validate(&oracle, &rest, offset, &next);
                assert_eq!(stats.equal_width_first_matches, 0, "{context}");
                assert_eq!(next.path().coverage(), fresh.path().coverage(), "{context}");
                assert_eq!(
                    next.path().range().map(|r| &r.path),
                    fresh.path().range().map(|r| &r.path),
                    "{context}"
                );
                assert_eq!(
                    cache_edges(&next, offset),
                    cache_edges(&fresh, 0),
                    "{context}: cache"
                );
                assert!(
                    stats.compared_positions.iter().all(|&p| *p >= offset),
                    "{context}: re-compared {:?}",
                    stats.compared_positions
                );
                assert_eq!(
                    stats
                        .compared_positions
                        .iter()
                        .map(|&p| *p - offset)
                        .collect::<Vec<_>>(),
                    fresh_compared.iter().map(|&p| *p).collect::<Vec<_>>(),
                    "{context}: compared positions"
                );
                chains += 1;
                response = next;
            }
        }
    }
    eprintln!("chained: {texts} texts, {chains} continuations");
}
