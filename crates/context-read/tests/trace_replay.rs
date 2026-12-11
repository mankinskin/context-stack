use context_read::{
    ReadDone,
    ReadStep,
    Reader,
};
use context_telemetry::{
    Signal,
    test,
};
use context_trace::{
    ToToken,
    positioned::{
        GraphRead,
        PositionedGraphRef,
        VertexRead,
        diff,
        fixtures::fixture_snapshots,
        replay::{
            GraphSignal,
            replay,
        },
    },
    signals::GraphAtom,
};

#[test]
fn every_fixture_read_replays_from_graph_signals() {
    for (name, fixture) in fixture_snapshots() {
        let graph = PositionedGraphRef::default();
        let records = {
            let span = test::span(&name);
            Reader::new(&graph).read_set(&fixture.corpus);
            span.recorder().records()
        };
        let signals: Vec<_> = records
            .iter()
            .filter(|record| record.target == GraphAtom::TARGET)
            .map(|record| {
                GraphSignal::decode(record)
                    .unwrap_or_else(|| panic!("{name}: malformed graph record: {record:?}"))
            })
            .collect();
        let replayed =
            replay(signals.iter().cloned()).unwrap_or_else(|error| panic!("{name}: {error}"));
        let difference = diff(&fixture.graph, &replayed.to_interchange());
        assert!(difference.is_empty(), "{name}: {difference:?}");

        // Interchange comparisons ignore IDs. Check the viewer's slot and
        // child addresses against the actual read as well.
        let graph = graph.read();
        assert_eq!(graph.vertex_count(), replayed.vertex_count(), "{name}");
        for (actual, replayed) in graph.vertices().zip(replayed.vertices()) {
            let actual_node = actual.node();
            let replayed_node = replayed.node();
            assert_eq!(actual.to_token(), replayed.to_token(), "{name}");
            assert_eq!(actual_node.atom(), replayed_node.atom(), "{name}");
            assert!(
                actual_node
                    .composite()
                    .into_iter()
                    .flat_map(|cover| cover.occurrences())
                    .eq(replayed_node
                        .composite()
                        .into_iter()
                        .flat_map(|cover| cover.occurrences())),
                "{name}: child addresses at {:?}",
                actual.to_token(),
            );
        }

        let steps: Vec<_> = records.iter().filter_map(ReadStep::decode).collect();
        let count =
            |matches: fn(&GraphSignal) -> bool| signals.iter().filter(|signal| matches(signal)).count();
        // Transient vertices can be gone at commit, and stabilization has
        // no persisted bit. Check those events against the step reports.
        assert_eq!(
            count(|signal| matches!(signal, GraphSignal::Stable(_))),
            steps.iter().map(|step| step.stabilized).sum::<usize>(),
            "{name}: stabilization events",
        );
        assert_eq!(
            count(|signal| matches!(signal, GraphSignal::Removed(_))),
            steps
                .iter()
                .map(|step| step.dissolved + step.discarded)
                .sum::<usize>(),
            "{name}: removal events",
        );
        assert_eq!(
            count(|signal| matches!(signal, GraphSignal::Commit(commit) if commit.stage.is_none())),
            records
                .iter()
                .filter_map(ReadDone::decode)
                .filter(|done| done.token.is_some())
                .count(),
            "{name}: stage commit boundaries",
        );
    }
}
