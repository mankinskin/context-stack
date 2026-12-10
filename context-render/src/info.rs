//! Read-only graph queries: inputs, vertex, validate.

use std::collections::{
    BTreeMap,
    BTreeSet,
};

use context_trace::{
    VertexIndex,
    positioned::{
        CompositionRead,
        GraphRead,
        NodeRef,
        VertexRead,
    },
};

use crate::{
    GraphView,
    text::{
        self,
        label_width,
    },
};
use context_api::{
    error::ApiError,
    types::{
        InputList,
        InputRecord,
        Limits,
        OccurrenceInfo,
        ParentInfo,
        ValidationReport,
        VertexInfo,
        VertexRef,
    },
};

/// `pending` are the vertices of finished sequences of a running read.
pub fn inputs(
    view: &GraphView<'_>,
    pending: &[usize],
    limits: &Limits,
) -> InputList {
    let limit = limits.limit.unwrap_or(usize::MAX);
    let label_width = limits.label_width.is_some().then(|| label_width(limits));
    InputList {
        total: view.inputs.len(),
        items: view
            .inputs
            .iter()
            .take(limit)
            .map(|input| InputRecord {
                vertex: label_width.map(|label_width| {
                    text::token_info(view.graph, VertexIndex(input.token), label_width)
                }),
                ..input.clone()
            })
            .collect(),
        pending: unrecorded(view, pending),
    }
}

/// The `pending` vertices that are not recorded inputs, without repeats.
pub fn unrecorded(
    view: &GraphView<'_>,
    pending: &[usize],
) -> Vec<usize> {
    let recorded: BTreeSet<usize> = view.inputs.iter().map(|input| input.token).collect();
    let mut seen = BTreeSet::new();
    pending
        .iter()
        .copied()
        .filter(|token| !recorded.contains(token) && seen.insert(*token))
        .collect()
}

/// The first `limit` parents of a vertex with all offsets, ordered by
/// parent width, index, and the number of distinct parents. Only the kept
/// parents are labelled.
pub(crate) fn parents(
    view: &GraphView<'_>,
    index: VertexIndex,
    label_width: usize,
    limit: usize,
) -> (Vec<ParentInfo>, usize) {
    let vertex = view.graph.vertex(index).expect("vertex of this graph");
    let mut by_parent: BTreeMap<(usize, usize), BTreeSet<usize>> = BTreeMap::new();
    for (parent, offset) in vertex.parents() {
        by_parent
            .entry((parent.width.0, parent.index.0))
            .or_default()
            .insert(offset.into());
    }
    let total = by_parent.len();
    let kept = by_parent
        .into_iter()
        .take(limit)
        .map(|((_, parent), offsets)| ParentInfo {
            parent: text::token_info(view.graph, VertexIndex(parent), label_width),
            offsets: offsets.into_iter().collect(),
        })
        .collect();
    (kept, total)
}

pub fn vertex(
    view: &GraphView<'_>,
    vertex: &VertexRef,
    limits: &Limits,
) -> Result<VertexInfo, ApiError> {
    let index = text::resolve_vertex(view.graph, vertex)?;
    let label_width = label_width(limits);
    let data = view.graph.vertex(index).expect("resolved vertex");
    let composition = match data.node() {
        NodeRef::Atom(_) => Vec::new(),
        // Bounded by the vertex itself: no limit.
        NodeRef::Composite(composition) => (0..composition.len())
            .filter_map(|k| composition.get(k))
            .map(|occurrence| OccurrenceInfo {
                offset: occurrence.offset.into(),
                child: text::token_info(view.graph, occurrence.child.index, label_width),
            })
            .collect(),
    };
    let (parents, parents_total) =
        parents(view, index, label_width, limits.limit.unwrap_or(usize::MAX));
    Ok(VertexInfo {
        token: match limits.span {
            Some(span) => text::span_info(view.graph, index, span)?,
            None => text::token_info(view.graph, index, label_width),
        },
        span: limits.span,
        is_atom: composition.is_empty(),
        composition,
        parents,
        parents_total,
        inputs: view
            .inputs
            .iter()
            .filter(|input| input.token == index.0)
            .map(|input| input.id)
            .collect(),
    })
}

/// Finished sequences of a running read (`pending`) count as inputs.
pub fn validate(
    view: &GraphView<'_>,
    pending: &[usize],
) -> ValidationReport {
    let errors: Vec<String> = view
        .graph
        .validate()
        .err()
        .map(|err| format!("{err:?}"))
        .into_iter()
        .collect();
    let retention_violations: Vec<_> = view
        .graph
        .retention_violations(
            view.inputs
                .iter()
                .map(|input| input.token)
                .chain(pending.iter().copied())
                .map(VertexIndex),
        )
        .into_iter()
        .map(|index| text::token_info(view.graph, index, text::DEFAULT_LABEL_WIDTH))
        .collect();
    ValidationReport {
        valid: errors.is_empty() && retention_violations.is_empty(),
        errors,
        retention_violations,
        pending_inputs: unrecorded(view, pending),
    }
}

#[cfg(test)]
mod tests {
    use context_trace::{
        HasVertexIndex,
        positioned::PositionedGraph,
    };

    use super::*;
    use context_api::types::{
        InputRecord,
        LabelWidth,
        Span,
    };

    use crate::testing::graph;

    fn meta(
        graph: &PositionedGraph,
        roots: &[VertexIndex],
    ) -> Vec<InputRecord> {
        roots
            .iter()
            .enumerate()
            .map(|(i, &root)| InputRecord {
                id: i as u32,
                label: format!("in{i}"),
                token: root.0,
                width: text::width(graph, root),
                read_at: String::new(),
                vertex: None,
            })
            .collect()
    }

    /// The retention check `validate` had before it used
    /// `retention_violations`.
    fn reference_violations(view: &GraphView<'_>) -> Vec<usize> {
        let inputs: BTreeSet<usize> = view.inputs.iter().map(|input| input.token).collect();
        view.graph
            .vertices()
            .filter(|vertex| matches!(vertex.node(), NodeRef::Composite(_)))
            .filter(|vertex| !inputs.contains(&vertex.vertex_index().0))
            .filter(|vertex| vertex.parent_count() < 2)
            .map(|vertex| vertex.vertex_index().0)
            .collect()
    }

    #[test]
    fn validate_reports_the_retention_violations_of_the_reference_check() {
        let (graph, roots) = graph(&["abcabca", "bcabcab", "the cat sat on the mat", "abab"]);
        // Dropping inputs from the log turns their vertices into violations.
        for kept in [&roots[..], &roots[..2], &roots[1..3], &[]] {
            let meta = meta(&graph, kept);
            let view = GraphView {
                name: "g",
                graph: &graph,
                inputs: &meta,
            };
            let report = validate(&view, &[]);
            let indices: Vec<usize> =
                report.retention_violations.iter().map(|vertex| vertex.index).collect();
            assert_eq!(indices, reference_violations(&view));
            assert_eq!(report.valid, indices.is_empty());
            assert_eq!(indices.is_empty(), kept.len() == roots.len());
        }
    }

    #[test]
    fn pending_inputs_count_as_inputs_and_are_marked() {
        let (graph, roots) = graph(&["abcabca", "bcabcab", "abab"]);
        let meta = meta(&graph, &roots[..1]);
        let view = GraphView {
            name: "g",
            graph: &graph,
            inputs: &meta,
        };
        let pending: Vec<usize> = roots.iter().map(|root| root.0).collect();
        let report = validate(&view, &pending);
        assert!(report.valid, "{report:?}");
        let marked: Vec<usize> = roots[1..].iter().map(|root| root.0).collect();
        assert_eq!(report.pending_inputs, marked);
        assert_eq!(inputs(&view, &pending, &Limits::default()).pending, marked);
        assert!(!validate(&view, &[]).valid);
    }

    #[test]
    fn inputs_label_their_vertex_only_when_asked() {
        let (graph, roots) = graph(&["hello world", "abc"]);
        let meta = meta(&graph, &roots);
        let view = GraphView {
            name: "g",
            graph: &graph,
            inputs: &meta,
        };
        let plain = inputs(&view, &[], &Limits::default());
        assert!(plain.items.iter().all(|item| item.vertex.is_none()));
        assert_eq!(plain.items, meta);
        let full = Limits {
            label_width: Some("full".parse().unwrap()),
            limit: Some(1),
            ..Limits::default()
        };
        let labelled = inputs(&view, &[], &full);
        assert_eq!(labelled.items.len(), 1);
        let vertex = labelled.items[0].vertex.as_ref().unwrap();
        assert_eq!((vertex.label.as_str(), vertex.index), ("hello world", roots[0].0));
        let short = Limits {
            label_width: Some(LabelWidth::Chars(3)),
            ..Limits::default()
        };
        let vertex = inputs(&view, &[], &short).items[0].vertex.clone().unwrap();
        assert_eq!((vertex.label.as_str(), vertex.label_truncated), ("hel", true));
    }

    #[test]
    fn parent_limits_keep_the_total() {
        let (graph, roots) = graph(&["xab", "yab", "zab", "abw", "abv"]);
        let meta = meta(&graph, &roots);
        let view = GraphView {
            name: "g",
            graph: &graph,
            inputs: &meta,
        };
        let ab = VertexRef::Text("ab".into());
        let all = vertex(&view, &ab, &Limits::default()).unwrap();
        assert_eq!((all.parents.len(), all.parents_total), (5, 5));
        let limits = Limits {
            limit: Some(1),
            ..Limits::default()
        };
        let one = vertex(&view, &ab, &limits).unwrap();
        assert_eq!((one.parents.len(), one.parents_total), (1, 5));
        assert_eq!(one.parents[0], all.parents[0]);
        let index = text::resolve_vertex(&graph, &ab).unwrap();
        let (kept, total) = parents(&view, index, 80, 0);
        assert_eq!((kept.len(), total), (0, 5));
    }

    #[test]
    fn vertex_span_labels() {
        let (graph, roots) = graph(&["hello world"]);
        let meta = meta(&graph, &roots);
        let view = GraphView {
            name: "g",
            graph: &graph,
            inputs: &meta,
        };
        let at = |span| {
            let limits = Limits {
                span: Some(span),
                ..Limits::default()
            };
            vertex(&view, &VertexRef::Index(roots[0].0), &limits)
        };
        assert_eq!(at(Span { start: 2, end: 7 }).unwrap().token.label, "llo w");
        let err = at(Span { start: 2, end: 12 }).unwrap_err();
        assert!(matches!(err, ApiError::InvalidInput(_)));
        assert!(err.to_string().contains("width 11"), "{err}");
    }
}
