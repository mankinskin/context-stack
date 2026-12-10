//! `retention_violations` against the two checks it replaces, the former
//! body of `validate_retention` and the retention part of `context-api`'s
//! `validate`, on every fixture, with and without injected violations.

use std::collections::{
    BTreeSet,
    HashSet,
};

use pretty_assertions::assert_eq;

use crate::{
    HasVertexIndex,
    graph::vertex::CommittedIndex,
    positioned::{
        GraphRead,
        NodeRef,
        PositionedError,
        PositionedGraph,
        VertexRead,
        fixtures::fixture_graphs,
    },
};

/// The body of `validate_retention` before `retention_violations`.
fn previous_validate_retention(
    graph: &PositionedGraph,
    inputs: &[CommittedIndex],
) -> Result<(), PositionedError> {
    let inputs: HashSet<CommittedIndex> = inputs.iter().copied().collect();
    for vertex in graph.vertices() {
        let index = vertex.vertex_index();
        if vertex.node().composite().is_none() || inputs.contains(&index) {
            continue;
        }
        let count = vertex.parent_count();
        if count < 2 {
            return Err(PositionedError::ParentCount {
                vertex: index,
                count,
            });
        }
    }
    Ok(())
}

/// The retention check of `context-api`'s `validate` (`info.rs` of `context-render`).
fn api_retention_violations(
    graph: &PositionedGraph,
    inputs: &[CommittedIndex],
) -> Vec<CommittedIndex> {
    let inputs: BTreeSet<usize> = inputs.iter().map(|input| input.0).collect();
    graph
        .vertices()
        .filter(|vertex| matches!(vertex.node(), NodeRef::Composite(_)))
        .filter(|vertex| !inputs.contains(&vertex.vertex_index().0))
        .filter(|vertex| vertex.parent_count() < 2)
        .map(|vertex| vertex.vertex_index())
        .collect()
}

fn assert_agree(
    name: &str,
    graph: &PositionedGraph,
    inputs: &[CommittedIndex],
) -> Vec<CommittedIndex> {
    let violations = graph.retention_violations(inputs.iter().copied());
    assert_eq!(violations, api_retention_violations(graph, inputs), "{name}");
    assert_eq!(
        graph.validate_retention(inputs.iter().copied()),
        previous_validate_retention(graph, inputs),
        "{name}"
    );
    violations
}

#[test]
fn retention_violations_match_previous_checks() {
    let mut injected = 0;
    for mut fixture in fixture_graphs() {
        let name = fixture.name.clone();
        let inputs: Vec<CommittedIndex> = fixture
            .corpus
            .iter()
            .map(|text| fixture.names[text].index)
            .collect();
        assert_eq!(assert_agree(&name, &fixture.graph, &inputs), vec![], "{name}");
        // Without inputs, every composite input with fewer than two parent
        // occurrences violates G6.
        let roots = assert_agree(&name, &fixture.graph, &[]);
        assert!(!roots.is_empty(), "{name}");
        assert!(roots.iter().all(|root| inputs.contains(root)), "{name}");

        // Inject: drop all but one parent occurrence of a retained
        // non-input composite.
        let graph = &mut fixture.graph;
        let Some(victim) = graph
            .vertices()
            .filter(|vertex| vertex.node().composite().is_some())
            .filter(|vertex| vertex.parent_count() >= 2)
            .map(|vertex| vertex.vertex_index())
            .find(|index| !inputs.contains(index))
        else {
            continue;
        };
        let parents = &mut graph.vertices[victim.0].parents;
        let (&parent, offsets) = parents.iter().next().unwrap();
        let offset = *offsets.first().unwrap();
        *parents = [(parent, [offset].into())].into();
        assert_eq!(assert_agree(&name, graph, &inputs), vec![victim], "{name}");
        assert_eq!(
            graph.validate_retention(inputs.iter().copied()),
            Err(PositionedError::ParentCount {
                vertex: victim,
                count: 1,
            }),
            "{name}"
        );
        injected += 1;
    }
    assert!(injected > 0, "no fixture with a retained non-input composite");
}
