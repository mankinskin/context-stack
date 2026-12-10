use crate::{
    Lookup,
    lookup,
};

use super::util::{
    fixture,
    span,
};

#[test]
fn outcomes() {
    let graph = fixture("repeat_abcabc").graph;

    assert_eq!(
        lookup(&graph, "").unwrap(),
        Lookup::NotFound {
            unknown: Vec::new(),
        }
    );
    assert_eq!(
        lookup(&graph, "zaxz").unwrap(),
        Lookup::NotFound {
            unknown: vec!['z', 'x'],
        }
    );
    assert_eq!(
        lookup(&graph, "z").unwrap(),
        Lookup::NotFound {
            unknown: vec!['z'],
        }
    );
    assert!(matches!(
        lookup(&graph, "abcabc").unwrap(),
        Lookup::Vertex {
            response: Some(_),
            ..
        }
    ));
    assert!(matches!(
        lookup(&graph, "a").unwrap(),
        Lookup::Vertex {
            response: None,
            ..
        }
    ));
    let Lookup::Contained { response } = lookup(&graph, "abca").unwrap() else {
        panic!("abca should be contained");
    };
    assert_eq!(response.span(), span(0, 4));
    let Lookup::Contained { response } = lookup(&graph, "bcab").unwrap() else {
        panic!("bcab should be contained");
    };
    assert_eq!(response.span(), span(1, 5));
    let Lookup::Partial { response, matched } = lookup(&graph, "cabb").unwrap() else {
        panic!("cabb should be partial");
    };
    assert_eq!(response.span(), span(2, 5));
    assert_eq!(matched, 3);
}

/// `search.compare` positions are leaf starts on both sides.
#[test]
fn compare_signals_carry_leaf_starts() {
    use context_telemetry::{
        Signal,
        test,
    };

    use crate::{
        Find,
        signals::SearchCompare,
    };

    let graph = fixture("repeat_abcabca").graph;
    let compares = |query: &str| {
        let trace = test::span(query);
        graph.find_ancestor(query.chars()).unwrap();
        trace
            .recorder()
            .records()
            .iter()
            .filter_map(SearchCompare::decode)
            .map(|c| (c.offset, c.query_pos, c.equal))
            .collect::<Vec<_>>()
    };
    // The first atom is the start; each pair is the start of the graph
    // leaf in its root and the start of the query leaf.
    assert_eq!(
        compares("abcab"),
        [(1, 1, true), (2, 2, true), (3, 3, true), (4, 4, true)]
    );
    assert_eq!(
        compares("bcab"),
        [(2, 1, true), (3, 2, true), (4, 3, true)]
    );
}

/// The `lookup` span records the query width as `chars`.
#[test]
fn lookup_span_records_chars() {
    use context_telemetry::{
        Field,
        RecordKind,
        test,
    };

    let graph = fixture("repeat_abcabc").graph;
    let trace = test::span("lookup");
    lookup(&graph, "abca").unwrap();
    let records = trace.recorder().records();
    let span = records
        .iter()
        .find(|r| r.kind == RecordKind::SpanNew && r.name == "lookup")
        .unwrap();
    assert!(matches!(span.fields.get("chars"), Some(Field::U64(4))));
}
