//! Search and its views (plan 01 §1.5).
//!
//! The outcome comes from `find_ancestor`.

use context_search::{
    Find,
    Response,
    SearchError,
    state::matched::PathCoverage,
};
use context_trace::{
    VertexIndex,
    positioned::{
        GraphRead,
        OccurrenceLocation,
        PositionedGraph,
    },
};

use super::{
    View,
    info,
    text::{
        self,
        DEFAULT_LIMIT,
        label_width,
    },
};
use context_api::{
    error::ApiError,
    types::{
        Coverage,
        Limits,
        ParentInfo,
        PathInfo,
        PathStep,
        SearchOutcome,
        SearchResult,
        SearchView,
        Span,
    },
};

pub(crate) fn search(
    view: &View<'_>,
    query: &str,
    search_view: SearchView,
    limits: &Limits,
) -> Result<SearchResult, ApiError> {
    let graph = view.graph;
    let label_width = label_width(limits);
    let found = find(graph, query)?;
    let outcome = found.outcome(graph, label_width);
    let mut result = SearchResult {
        graph: view.name.to_string(),
        query: query.to_string(),
        outcome,
        path: None,
        parents: None,
        parents_total: None,
    };
    let limit = limits.limit.unwrap_or(DEFAULT_LIMIT);
    match search_view {
        SearchView::Summary => {},
        SearchView::Path => {
            result.path = found
                .response()
                .map(|response| path_info(graph, response, label_width));
        },
        SearchView::Parents => {
            let (parents, total) = match &found {
                Found::Vertex { token, .. } => info::parents(view, *token, label_width, limit),
                Found::InHost { response } if limit > 0 => {
                    let span = response.span();
                    let parent = ParentInfo {
                        parent: text::token_info(graph, response.root_token().index, label_width),
                        offsets: vec![span.start.into()],
                    };
                    (vec![parent], 1)
                },
                Found::InHost { .. } => (Vec::new(), 1),
                _ => (Vec::new(), 0),
            };
            result.parents = Some(parents);
            result.parents_total = Some(total);
        },
    }
    Ok(result)
}

enum Found {
    NotFound(Vec<char>),
    /// `response` is `None` if the query was a single token the search
    /// refused to search beyond.
    Vertex {
        token: VertexIndex,
        response: Option<Response>,
    },
    InHost {
        response: Response,
    },
    Partial {
        response: Response,
        query_chars: usize,
    },
}

fn find(
    graph: &PositionedGraph,
    query: &str,
) -> Result<Found, ApiError> {
    let mut unknown = Vec::new();
    for c in query.chars() {
        if graph.atom(&c).is_none() && !unknown.contains(&c) {
            unknown.push(c);
        }
    }
    if query.is_empty() || !unknown.is_empty() {
        return Ok(Found::NotFound(unknown));
    }
    let response = match graph.find_ancestor(query.chars()) {
        Ok(response) => response,
        Err(SearchError::SingleIndex(token)) => {
            return Ok(Found::Vertex {
                token: token.index,
                response: None,
            });
        },
        Err(SearchError::EmptyPatterns) => return Ok(Found::NotFound(Vec::new())),
        Err(error) => return Err(ApiError::Internal(format!("search failed: {error}"))),
    };
    Ok(if response.query_exhausted() && response.is_entire_root() {
        Found::Vertex {
            token: response.root_token().index,
            response: Some(response),
        }
    } else if response.query_exhausted() {
        Found::InHost { response }
    } else {
        Found::Partial {
            response,
            query_chars: query.chars().count(),
        }
    })
}

impl Found {
    fn response(&self) -> Option<&Response> {
        match self {
            Self::NotFound(_) => None,
            Self::Vertex { response, .. } => response.as_ref(),
            Self::InHost { response } | Self::Partial { response, .. } => Some(response),
        }
    }

    fn outcome(
        &self,
        graph: &PositionedGraph,
        label_width: usize,
    ) -> SearchOutcome {
        let span_of = |response: &Response| {
            let span = response.span();
            Span {
                start: span.start.into(),
                end: span.end.into(),
            }
        };
        let host_of =
            |response: &Response| text::token_info(graph, response.root_token().index, label_width);
        match self {
            Self::NotFound(unknown_chars) => SearchOutcome::NotFound {
                unknown_chars: unknown_chars.clone(),
            },
            Self::Vertex { token, .. } => SearchOutcome::Vertex {
                token: text::token_info(graph, *token, label_width),
            },
            Self::InHost { response } => SearchOutcome::InHost {
                host: host_of(response),
                span: span_of(response),
            },
            Self::Partial {
                response,
                query_chars,
            } => {
                let end: usize = response.checkpoint_position().into();
                let start: usize = response.query_start().into();
                SearchOutcome::Partial {
                    host: host_of(response),
                    span: span_of(response),
                    matched_chars: end - start,
                    query_chars: *query_chars,
                }
            },
        }
    }
}

fn path_info(
    graph: &PositionedGraph,
    response: &Response,
    label_width: usize,
) -> PathInfo {
    let path = response.path();
    let span = response.span();
    let step = |location: &OccurrenceLocation| PathStep {
        parent: text::token_info(graph, location.parent, label_width),
        offset: location.offset.into(),
        child: text::token_info(graph, location.child, label_width),
    };
    PathInfo {
        root: text::token_info(graph, response.root_token().index, label_width),
        coverage: match path {
            PathCoverage::EntireRoot(_) => Coverage::EntireRoot,
            PathCoverage::Prefix(_) => Coverage::Prefix,
            PathCoverage::Postfix(_) => Coverage::Postfix,
            PathCoverage::Range(_) => Coverage::Range,
        },
        span: Span {
            start: span.start.into(),
            end: span.end.into(),
        },
        query_start: response.query_start().into(),
        checkpoint_position: response.checkpoint_position().into(),
        query_exhausted: response.query_exhausted(),
        start_path: path
            .start_path()
            .map(|start| start.top_down().map(step).collect())
            .unwrap_or_default(),
        end_path: path
            .end_path()
            .map(|end| end.top_down().map(step).collect())
            .unwrap_or_default(),
        generation: response.generation().base,
    }
}

#[cfg(test)]
mod tests {
    use context_trace::positioned::PositionedGraphRef;

    use super::*;

    fn graph(inputs: &[&str]) -> PositionedGraph {
        let graph = PositionedGraphRef::new(PositionedGraph::default());
        for input in inputs {
            context_read::read(&graph, input.chars()).unwrap();
        }
        graph.read().clone()
    }

    #[test]
    fn outcomes() {
        let graph = graph(&["abcabc"]);
        let outcome = |query: &str| find(&graph, query).unwrap().outcome(&graph, 80);
        assert_eq!(outcome(""), SearchOutcome::NotFound { unknown_chars: vec![] });
        assert_eq!(outcome("zaxz"), SearchOutcome::NotFound { unknown_chars: vec!['z', 'x'] });
        assert!(matches!(
            outcome("abca"),
            SearchOutcome::InHost { span: Span { start: 0, end: 4 }, .. }
        ));
        assert!(matches!(
            outcome("bcab"),
            SearchOutcome::InHost { span: Span { start: 1, end: 5 }, .. }
        ));
        assert!(matches!(
            outcome("cabb"),
            SearchOutcome::Partial { matched_chars: 3, query_chars: 4, .. }
        ));
    }
}
