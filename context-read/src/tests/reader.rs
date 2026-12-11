//! [`Reader`] reads sets of sequences and reports them through signals, and
//! read graphs survive a serde round trip slot for slot.

use std::sync::{
    Arc,
    Mutex,
};

use context_telemetry::{
    Field,
    Interest,
    RecordKind,
    Signal,
    attach,
    from_fn,
    test,
};
use context_trace::{
    Token,
    VertexIndex,
    positioned::{
        GraphRead,
        PositionedGraph,
        PositionedGraphRef,
        VertexNode,
        string_repr,
    },
};
use pretty_assertions::assert_eq;

use crate::{
    ReadDone,
    ReadSequence,
    ReadSet,
    ReadStep,
    Reader,
    StepKind,
    read,
};

const INPUTS: [&str; 6] = ["abab", "aaaa", "abc", "bcab", "abcabca", "ababcabab"];

fn text(
    graph: &PositionedGraphRef,
    token: Token,
) -> String {
    {
        let graph = graph.read();
        string_repr(graph.vertex(token.index).unwrap())
    }
}

#[test]
fn read_set_returns_tokens_by_input_index() {
    let graph = PositionedGraphRef::default();
    let tokens = Reader::new(&graph).read_set(&["abc", "", "ab", "abc"]);
    let [Some(abc), None, Some(ab), Some(again)] = tokens[..] else {
        panic!("unexpected tokens {tokens:?}");
    };
    assert_eq!(abc, again);
    assert_eq!((abc.width.0, ab.width.0), (3, 2));
    assert_eq!(text(&graph, abc), "abc");
    assert_eq!(text(&graph, ab), "ab");
}

#[test]
fn recording_does_not_change_the_graph() {
    let plain = PositionedGraphRef::default();
    let recorded = PositionedGraphRef::default();
    let plain_tokens = Reader::new(&plain).read_set(&INPUTS);
    let trace = test::span("recording");
    let recorded_tokens = Reader::new(&recorded).read_set(&INPUTS);
    assert!(!trace.recorder().signals::<ReadStep>().is_empty());
    assert_eq!(recorded_tokens, plain_tokens);
    assert_eq!(recorded.read().to_interchange(), plain.read().to_interchange());
}

#[test]
fn the_committed_graph_changes_only_at_done() {
    let graph = PositionedGraphRef::default();
    let observed = Arc::new(Mutex::new(Vec::new()));
    let sink = from_fn({
        let graph = graph.clone();
        let observed = observed.clone();
        move |record| {
            // read.done is emitted under the graph's write lock: the next
            // record sees the commit.
            if ReadSet::decode(record).is_none()
                && ReadSequence::decode(record).is_none()
                && ReadStep::decode(record).is_none()
            {
                return;
            }
            let generation = graph.read().generation().base;
            let allowed_change = ReadStep::decode(record)
                .is_some_and(|step| step.kind == StepKind::Unknown)
                || ReadSequence::decode(record).is_some_and(|sequence| sequence.sequence > 0);
            observed.lock().unwrap().push((generation, allowed_change));
        }
    });
    test::init();
    let span = tracing::info_span!("committed_graph_generation");
    attach(
        &span,
        Interest {
            targets: &[ReadStep::TARGET],
            names: &[ReadSet::NAME, ReadSequence::NAME, ReadStep::NAME],
            level: ReadStep::LEVEL,
            spans: false,
        },
        Arc::new(sink),
    )
    .unwrap();
    span.in_scope(|| Reader::new(&graph).read_set(&["abab", "ab"]));

    let observed = observed.lock().unwrap();
    assert!(!observed.is_empty());
    assert!(
        observed.windows(2).any(|pair| pair[0].0 != pair[1].0),
        "the read should change the committed generation"
    );
    assert!(
        observed.windows(2).all(|pair| pair[0].0 == pair[1].0 || pair[1].1),
        "generation changed outside an unknown step or after read.done: {observed:?}"
    );
}

#[test]
fn reader_read_equals_read() {
    let by_reader = PositionedGraphRef::default();
    let by_function = PositionedGraphRef::default();
    for input in INPUTS {
        assert_eq!(
            Reader::new(&by_reader).read(input),
            read(&by_function, input.chars()),
            "{input}"
        );
    }
    assert_eq!(by_reader.read().to_interchange(), by_function.read().to_interchange());
}

fn id(field: &Field) -> usize {
    match field {
        Field::U64(value) => *value as usize,
        other => panic!("{other:?}"),
    }
}

#[test]
fn signals_frame_each_sequence() {
    let sequences = ["abab", "", "abcabc", "abab"];
    let graph = PositionedGraphRef::default();
    let trace = test::span("frame");
    Reader::new(&graph).read_set(&sequences);
    let records = trace.recorder().records();

    let set = records.iter().find(|record| ReadSet::decode(record).is_some()).unwrap();
    assert_eq!(
        ReadSet::decode(set),
        Some(ReadSet { sequences: 4, chars: 14 })
    );
    let events: Vec<_> = records
        .iter()
        .filter(|record| record.kind == RecordKind::Event && record.target == ReadStep::TARGET)
        .collect();
    assert!(std::ptr::eq(events[0], set), "read.set comes first");
    let set_span = set.span.unwrap();
    let set_new = records.iter().find(|record| record.kind == RecordKind::SpanNew && record.span == Some(set_span)).unwrap();
    assert_eq!(set_new.name, "read_set");
    assert_eq!((id(&set_new.fields["sequences"]), id(&set_new.fields["chars"])), (4, 14));

    let spans = |index: usize| -> Vec<u64> {
        records
            .iter()
            .filter(|record| {
                record.kind == RecordKind::SpanNew
                    && record.name == "sequence"
                    && id(&record.fields["sequence"]) == index
            })
            .map(|record| {
                assert_eq!(record.parent, Some(set_span));
                assert_eq!(id(&record.fields["chars"]), sequences[index].chars().count());
                record.span.unwrap()
            })
            .collect()
    };
    let mut cursor = 1;
    for (index, sequence) in sequences.iter().enumerate() {
        let [span] = spans(index)[..] else {
            panic!("one span for sequence {index}");
        };
        let mine: Vec<_> = events[cursor..].iter().take_while(|record| record.span == Some(span)).collect();
        cursor += mine.len();
        let chars = sequence.chars().count();
        assert_eq!(ReadSequence::decode(mine[0]), Some(ReadSequence { sequence: index, chars }));
        let done = ReadDone::decode(mine[mine.len() - 1]).expect("read.done is last");
        assert_eq!(done.sequence, index);
        let steps: Vec<ReadStep> = mine[1..mine.len() - 1].iter().map(|record| ReadStep::decode(record).unwrap()).collect();
        assert_eq!(steps.is_empty(), chars == 0);
        assert!(steps.iter().all(|step| step.sequence == index));
        assert!(steps.windows(2).all(|pair| pair[0].root <= pair[1].root));
        assert_eq!(steps.last().map_or(0, |step| step.root), chars);
        assert_eq!(done.token.is_none(), chars == 0);
        assert_eq!(done.width, chars);
    }
    assert_eq!(cursor, events.len());
}

fn assert_identical(
    expected: &PositionedGraph,
    actual: &PositionedGraph,
) {
    assert_eq!(actual.generation(), expected.generation());
    assert_eq!(actual.vertex_count(), expected.vertex_count());
    for slot in 0..expected.vertex_count() {
        let (e, a) = (
            expected.vertex_data(VertexIndex(slot)).unwrap(),
            actual.vertex_data(VertexIndex(slot)).unwrap(),
        );
        assert_eq!(a.index(), e.index());
        assert_eq!(a.width(), e.width(), "{e}");
        assert_eq!(a.node(), e.node(), "{e}");
        assert_eq!(a.parents(), e.parents(), "{e}");
        #[cfg(debug_assertions)]
        assert_eq!(a.label(), e.label(), "{e}");
    }
    assert_eq!(actual.to_interchange(), expected.to_interchange());
}

#[test]
fn read_graphs_round_trip_slot_for_slot() {
    let graph = PositionedGraphRef::default();
    for input in INPUTS {
        read(&graph, input.chars()).unwrap();
        let graph = graph.read();
        let json = serde_json::to_string(&*graph).unwrap();
        let from_json: PositionedGraph = serde_json::from_str(&json).unwrap();
        assert_identical(&graph, &from_json);
        let bytes = bincode::serialize(&*graph).unwrap();
        let from_bincode: PositionedGraph = bincode::deserialize(&bytes).unwrap();
        assert_identical(&graph, &from_bincode);
    }
    // Some atom follows some composite (`abc` creates `c` after `ab`).
    let graph = graph.read();
    let is_atom =
        |slot: usize| matches!(graph.vertex_data(VertexIndex(slot)).unwrap().node(), VertexNode::Atom(_));
    let first_composite = (0..graph.vertex_count()).find(|&slot| !is_atom(slot)).unwrap();
    assert!((first_composite..graph.vertex_count()).any(is_atom));
}

/// `abab` first, so the atom `c` of `abc` gets a higher index than the
/// composites `ab` and `abab`.
#[test]
fn late_atoms_round_trip() {
    let graph = PositionedGraphRef::default();
    let abab = read(&graph, "abab".chars()).unwrap();
    read(&graph, "abc".chars()).unwrap();
    let graph = graph.read();
    let c = (0..graph.vertex_count())
        .find(|&slot| graph.vertex_data(VertexIndex(slot)).unwrap().node() == &VertexNode::Atom('c'))
        .unwrap();
    let ab = graph.vertex_data(abab.index).unwrap().composition().unwrap().occurrences()[0]
        .child;
    assert_eq!(ab.width.0, 2);
    assert!(c > ab.index.0 && c > abab.index.0, "c {} must follow ab and abab", c);
    let json = serde_json::to_string(&*graph).unwrap();
    assert_identical(&graph, &serde_json::from_str(&json).unwrap());
}
