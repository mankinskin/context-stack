//! A graph built by reading inputs, for the tests of this crate and of
//! `context-format`.

use context_trace::{
    VertexIndex,
    positioned::{
        PositionedGraph,
        PositionedGraphRef,
    },
};

pub fn graph(inputs: &[&str]) -> (PositionedGraph, Vec<VertexIndex>) {
    let graph = PositionedGraphRef::new(PositionedGraph::default());
    let roots = inputs
        .iter()
        .map(|input| context_read::read(&graph, input.chars()).unwrap().index)
        .collect();
    let graph = graph.read().clone();
    (graph, roots)
}
