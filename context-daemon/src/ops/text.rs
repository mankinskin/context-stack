//! Reading text out of the graph without expanding whole vertices.

use std::ops::Range;

use context_search::Find;
use context_trace::{
    HasVertexIndex,
    Wide,
    VertexIndex,
    positioned::{
        self,
        GraphRead,
        PositionedGraph,
    },
};

use context_api::{
    error::ApiError,
    types::{
        LabelWidth,
        Limits,
        Span,
        TokenInfo,
        VertexRef,
    },
};

pub(crate) const DEFAULT_LABEL_WIDTH: usize = 80;
pub(crate) const DEFAULT_LIMIT: usize = 50;

pub(crate) fn label_width(limits: &Limits) -> usize {
    limits.label_width.map_or(DEFAULT_LABEL_WIDTH, LabelWidth::chars)
}

pub(crate) fn width(
    graph: &PositionedGraph,
    index: VertexIndex,
) -> usize {
    graph.vertex(index).expect("vertex of this graph").width().0
}

pub(crate) fn text_range(
    graph: &PositionedGraph,
    index: VertexIndex,
    range: Range<usize>,
) -> String {
    let mut out = String::with_capacity(range.len());
    positioned::read_range(
        graph.vertex(index).expect("vertex of this graph"),
        range,
        &mut out,
    );
    out
}

/// The whole text of a vertex.
pub(crate) fn text(
    graph: &PositionedGraph,
    index: VertexIndex,
) -> String {
    text_range(graph, index, 0..width(graph, index))
}

pub(crate) fn token_info(
    graph: &PositionedGraph,
    index: VertexIndex,
    label_width: usize,
) -> TokenInfo {
    let width = width(graph, index);
    let shown = width.min(label_width);
    TokenInfo {
        index: index.0,
        width,
        label: text_range(graph, index, 0..shown),
        label_truncated: shown < width,
    }
}

/// Vertex `index` labelled with its chars `span`; an invalid-input error
/// naming the width if the span is reversed or ends beyond the width.
pub(crate) fn span_info(
    graph: &PositionedGraph,
    index: VertexIndex,
    span: Span,
) -> Result<TokenInfo, ApiError> {
    let width = width(graph, index);
    if span.start > span.end || span.end > width {
        return Err(ApiError::InvalidInput(format!(
            "span {span} is outside vertex #{} of width {width}",
            index.0
        )));
    }
    Ok(TokenInfo {
        index: index.0,
        width,
        label: text_range(graph, index, span.start..span.end),
        label_truncated: span.end - span.start < width,
    })
}

/// Resolve a vertex reference; text must be a vertex itself.
pub(crate) fn resolve_vertex(
    graph: &PositionedGraph,
    vertex: &VertexRef,
) -> Result<VertexIndex, ApiError> {
    match vertex {
        VertexRef::Index(index) => {
            let index = VertexIndex(*index);
            graph
                .vertex(index)
                .map(|_| index)
                .ok_or_else(|| ApiError::VertexNotFound {
                    vertex: format!("#{}", index.0),
                })
        },
        VertexRef::Text(text) => {
            let mut chars = text.chars();
            if let (Some(atom), None) = (chars.next(), chars.next()) {
                return graph.atom(&atom).map(|vertex| vertex.vertex_index()).ok_or_else(|| {
                    ApiError::NotAVertex {
                        text: text.clone(),
                        host: None,
                    }
                });
            }
            let not_a_vertex = |host: Option<String>| ApiError::NotAVertex {
                text: text.clone(),
                host,
            };
            let response = graph
                .find_ancestor(text.chars())
                .map_err(|_| not_a_vertex(None))?;
            let root = response.root_token();
            if response.query_exhausted() && response.is_entire_root() {
                Ok(root.index)
            } else if response.query_exhausted() {
                let host = token_info(graph, root.index, DEFAULT_LABEL_WIDTH);
                Err(not_a_vertex(Some(format!("#{} \"{}\"", host.index, host.label))))
            } else {
                Err(not_a_vertex(None))
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use context_trace::positioned::PositionedGraphRef;

    use super::*;

    fn graph(inputs: &[&str]) -> (PositionedGraph, Vec<VertexIndex>) {
        let graph = PositionedGraphRef::new(PositionedGraph::default());
        let roots = inputs
            .iter()
            .map(|input| context_read::read(&graph, input.chars()).unwrap().index)
            .collect();
        let graph = graph.read().clone();
        (graph, roots)
    }

    #[test]
    fn ranges_equal_string_slices() {
        let inputs = ["abcabca", "bcabcab", "aaaaaa", "the cat sat on the mat"];
        let (graph, roots) = graph(&inputs);
        for (input, root) in inputs.iter().zip(roots) {
            let chars: Vec<char> = input.chars().collect();
            assert_eq!(text(&graph, root), *input);
            for start in 0..chars.len() {
                for end in start..=chars.len() {
                    let expected: String = chars[start..end].iter().collect();
                    assert_eq!(text_range(&graph, root, start..end), expected);
                }
            }
        }
    }

    #[test]
    fn labels() {
        let (graph, roots) = graph(&["hello world"]);
        let info = token_info(&graph, roots[0], 5);
        assert_eq!((info.label.as_str(), info.label_truncated, info.width), ("hello", true, 11));
        let full = Limits {
            label_width: Some("full".parse().unwrap()),
            ..Limits::default()
        };
        let info = token_info(&graph, roots[0], label_width(&full));
        assert_eq!((info.label.as_str(), info.label_truncated), ("hello world", false));
        let info = span_info(&graph, roots[0], Span { start: 6, end: 11 }).unwrap();
        assert_eq!((info.label.as_str(), info.label_truncated), ("world", true));
        assert!(span_info(&graph, roots[0], Span { start: 0, end: 11 }).is_ok_and(|i| !i.label_truncated));
        for span in [Span { start: 0, end: 12 }, Span { start: 5, end: 4 }] {
            let err = span_info(&graph, roots[0], span).unwrap_err().to_string();
            assert!(err.contains("width 11"), "{err}");
        }
    }

    #[test]
    fn resolve_text_vertices() {
        let (graph, roots) = graph(&["abcabc"]);
        assert_eq!(resolve_vertex(&graph, &VertexRef::Text("abcabc".into())).unwrap(), roots[0]);
        let abc = resolve_vertex(&graph, &VertexRef::Text("abc".into())).unwrap();
        assert_eq!(text(&graph, abc), "abc");
        assert!(matches!(
            resolve_vertex(&graph, &VertexRef::Text("bca".into())),
            Err(ApiError::NotAVertex { host: Some(_), .. })
        ));
        assert!(matches!(
            resolve_vertex(&graph, &VertexRef::Text("xyz".into())),
            Err(ApiError::NotAVertex { host: None, .. })
        ));
        let a = resolve_vertex(&graph, &VertexRef::Text("a".into())).unwrap();
        assert_eq!(text(&graph, a), "a");
        assert!(matches!(
            resolve_vertex(&graph, &VertexRef::Text("z".into())),
            Err(ApiError::NotAVertex { host: None, .. })
        ));
        assert!(matches!(
            resolve_vertex(&graph, &VertexRef::Index(999)),
            Err(ApiError::VertexNotFound { .. })
        ));
    }
}
