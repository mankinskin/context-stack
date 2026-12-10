//! Everything the trace viewer needs from one read: every signal group is
//! emitted and the spans nest as `read_set › sequence › (search | lookup
//! [› search] | insert)`.
use std::collections::HashMap;

use context_read::{
    ReadDone,
    ReadExpand,
    ReadSequence,
    ReadSet,
    ReadStep,
    Reader,
};
use context_search::signals::{
    SearchCompare,
    SearchMatch,
    SearchParent,
    SearchStart,
};
use context_insert::signals::{
    InsertJoin,
    InsertSplit,
};
use context_telemetry::{
    Field,
    Record,
    RecordKind,
    Signal,
    test,
};
use context_trace::{
    positioned::PositionedGraphRef,
    signals::{
        GraphAtom,
        GraphChild,
        GraphCommit,
        GraphRemoved,
        GraphStable,
        GraphVertex,
    },
};

const GROUPS: [(&str, &[&str]); 4] = [
    (
        "read",
        &[
            ReadSet::NAME,
            ReadSequence::NAME,
            ReadStep::NAME,
            ReadExpand::NAME,
            ReadDone::NAME,
        ],
    ),
    (
        "search",
        &[
            SearchStart::NAME,
            SearchParent::NAME,
            SearchCompare::NAME,
            SearchMatch::NAME,
        ],
    ),
    ("insert", &[InsertSplit::NAME, InsertJoin::NAME]),
    (
        "graph",
        &[
            GraphAtom::NAME,
            GraphVertex::NAME,
            GraphChild::NAME,
            GraphRemoved::NAME,
            GraphStable::NAME,
            GraphCommit::NAME,
        ],
    ),
];

/// Names of the spans from the outermost one below the test span.
fn path(
    spans: &HashMap<u64, (&'static str, Option<u64>)>,
    mut span: Option<u64>,
) -> Vec<&'static str> {
    let mut names = Vec::new();
    while let Some((name, parent)) = span.and_then(|span| spans.get(&span)) {
        names.push(*name);
        span = *parent;
    }
    names.reverse();
    names.retain(|name| *name != "test");
    names
}

#[test]
fn one_read_has_every_signal_group_and_nested_spans() {
    let graph = PositionedGraphRef::default();
    let trace = test::span("coverage");
    Reader::new(&graph).read_set(&["abcabca", "abcbcabcbc", "bcabcab", "abcabcabc", "ababab"]);
    let records = trace.recorder().records();

    for (group, names) in GROUPS {
        for name in names {
            assert!(
                records
                    .iter()
                    .any(|record| record.kind == RecordKind::Event && record.name == *name),
                "no `{name}` signal of group `{group}`",
            );
        }
    }
    let accepted = |value: bool| {
        records
            .iter()
            .filter_map(ReadExpand::decode)
            .any(|expand| expand.accepted == value)
    };
    assert!(accepted(true) && accepted(false), "accepted and rejected probes");
    assert!(
        records
            .iter()
            .filter_map(SearchCompare::decode)
            .any(|compare| !compare.equal),
        "a failed comparison",
    );

    for name in ["read_set", "sequence", "search", "lookup", "insert"] {
        assert!(
            records
                .iter()
                .any(|record| record.kind == RecordKind::SpanNew && record.name == name),
            "no `{name}` span",
        );
    }
    for record in records
        .iter()
        .filter(|record| record.kind == RecordKind::SpanNew && record.name == "lookup")
    {
        assert!(
            matches!(record.fields.get("chars"), Some(Field::U64(chars)) if *chars >= 2),
            "lookup span without atom count `chars`: {record:?}",
        );
    }
    let spans: HashMap<_, _> = records
        .iter()
        .filter(|record| record.kind == RecordKind::SpanNew)
        .map(|record| (record.span.unwrap(), (record.name, record.parent)))
        .collect();
    let allowed: [&[&str]; 5] = [
        &[],
        &["search"],
        &["lookup"],
        &["lookup", "search"],
        &["insert"],
    ];
    for record in records.iter().filter(|record| record.kind == RecordKind::SpanNew) {
        if !["search", "lookup", "insert"].contains(&record.name) {
            continue;
        }
        let names = path(&spans, record.span);
        assert_eq!(names[..2], ["read_set", "sequence"], "{names:?}");
        assert!(allowed.contains(&&names[2..]), "{names:?}");
    }
    let last = |record: &Record| path(&spans, record.span).last().copied();
    for record in records.iter().filter(|record| record.kind == RecordKind::Event) {
        match record.name.split('.').next().unwrap() {
            "search" => assert_eq!(last(record), Some("search"), "{}", record.name),
            "insert" => assert_eq!(last(record), Some("insert"), "{}", record.name),
            "graph" => assert!(path(&spans, record.span).starts_with(&["read_set", "sequence"])),
            _ => {},
        }
    }
}
