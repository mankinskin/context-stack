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

use super::{
    View,
    text::{
        self,
        label_width,
    },
};
use crate::{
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

pub(crate) fn inputs(
    view: &View<'_>,
    limits: &Limits,
) -> InputList {
    let limit = limits.limit.unwrap_or(usize::MAX);
    let label_width = limits.label_width.is_some().then(|| label_width(limits));
    InputList {
        total: view.meta.inputs.len(),
        items: view
            .meta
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
    }
}

/// Parents of a vertex with all offsets, ordered by parent width, index.
pub(crate) fn parents(
    view: &View<'_>,
    index: VertexIndex,
    label_width: usize,
) -> Vec<ParentInfo> {
    let vertex = view.graph.vertex(index).expect("vertex of this graph");
    let mut by_parent: BTreeMap<(usize, usize), BTreeSet<usize>> = BTreeMap::new();
    for (parent, offset) in vertex.parents() {
        by_parent
            .entry((parent.width.0, parent.index.0))
            .or_default()
            .insert(offset.into());
    }
    by_parent
        .into_iter()
        .map(|((_, parent), offsets)| ParentInfo {
            parent: text::token_info(view.graph, VertexIndex(parent), label_width),
            offsets: offsets.into_iter().collect(),
        })
        .collect()
}

pub(crate) fn vertex(
    view: &View<'_>,
    vertex: &VertexRef,
    limits: &Limits,
) -> Result<VertexInfo, ApiError> {
    let index = text::resolve_vertex(view.graph, vertex)?;
    let label_width = label_width(limits);
    let data = view.graph.vertex(index).expect("resolved vertex");
    let composition = match data.node() {
        NodeRef::Atom(_) => Vec::new(),
        NodeRef::Composite(composition) => (0..composition.len())
            .filter_map(|k| composition.get(k))
            .map(|occurrence| OccurrenceInfo {
                offset: occurrence.offset.into(),
                child: text::token_info(view.graph, occurrence.child.index, label_width),
            })
            .collect(),
    };
    Ok(VertexInfo {
        token: match limits.span {
            Some(span) => text::span_info(view.graph, index, span)?,
            None => text::token_info(view.graph, index, label_width),
        },
        span: limits.span,
        is_atom: composition.is_empty(),
        composition,
        parents: parents(view, index, label_width),
        inputs: view
            .meta
            .inputs
            .iter()
            .filter(|input| input.token == index.0)
            .map(|input| input.id)
            .collect(),
    })
}

pub(crate) fn validate(view: &View<'_>) -> ValidationReport {
    let errors: Vec<String> = view
        .graph
        .validate()
        .err()
        .map(|err| format!("{err:?}"))
        .into_iter()
        .collect();
    let retention_violations: Vec<_> = view
        .graph
        .retention_violations(view.meta.inputs.iter().map(|input| VertexIndex(input.token)))
        .into_iter()
        .map(|index| text::token_info(view.graph, index, text::DEFAULT_LABEL_WIDTH))
        .collect();
    ValidationReport {
        valid: errors.is_empty() && retention_violations.is_empty(),
        errors,
        retention_violations,
    }
}

#[cfg(test)]
mod tests {
    use context_trace::{
        HasVertexIndex,
        positioned::PositionedGraph,
    };

    use super::*;
    use crate::{
        ops::render::tests::graph,
        store::file::GraphMeta,
        types::{
            InputRecord,
            LabelWidth,
            Span,
        },
    };

    fn meta(
        graph: &PositionedGraph,
        roots: &[VertexIndex],
    ) -> GraphMeta {
        let mut meta = GraphMeta::new("g");
        meta.inputs = roots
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
            .collect();
        meta
    }

    /// The retention check `validate` had before it used
    /// `retention_violations`.
    fn reference_violations(view: &View<'_>) -> Vec<usize> {
        let inputs: BTreeSet<usize> = view.meta.inputs.iter().map(|input| input.token).collect();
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
            let view = View {
                name: "g",
                graph: &graph,
                meta: &meta,
            };
            let report = validate(&view);
            let indices: Vec<usize> =
                report.retention_violations.iter().map(|vertex| vertex.index).collect();
            assert_eq!(indices, reference_violations(&view));
            assert_eq!(report.valid, indices.is_empty());
            assert_eq!(indices.is_empty(), kept.len() == roots.len());
        }
    }

    #[test]
    fn inputs_label_their_vertex_only_when_asked() {
        let (graph, roots) = graph(&["hello world", "abc"]);
        let meta = meta(&graph, &roots);
        let view = View {
            name: "g",
            graph: &graph,
            meta: &meta,
        };
        let plain = inputs(&view, &Limits::default());
        assert!(plain.items.iter().all(|item| item.vertex.is_none()));
        assert_eq!(plain.items, meta.inputs);
        let full = Limits {
            label_width: Some("full".parse().unwrap()),
            limit: Some(1),
            ..Limits::default()
        };
        let labelled = inputs(&view, &full);
        assert_eq!(labelled.items.len(), 1);
        let vertex = labelled.items[0].vertex.as_ref().unwrap();
        assert_eq!((vertex.label.as_str(), vertex.index), ("hello world", roots[0].0));
        let short = Limits {
            label_width: Some(LabelWidth::Chars(3)),
            ..Limits::default()
        };
        let vertex = inputs(&view, &short).items[0].vertex.clone().unwrap();
        assert_eq!((vertex.label.as_str(), vertex.label_truncated), ("hel", true));
    }

    #[test]
    fn vertex_span_labels() {
        let (graph, roots) = graph(&["hello world"]);
        let meta = meta(&graph, &roots);
        let view = View {
            name: "g",
            graph: &graph,
            meta: &meta,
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
