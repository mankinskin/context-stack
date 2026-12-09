//! Search and its views (plan 01 §1.5).
//!
//! Map positioned lookups to protocol outcomes and views.

use context_search::{
    Lookup,
    Response,
    lookup,
    state::matched::PathCoverage,
};
use context_trace::{
    positioned::{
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
    let found = lookup(graph, query)
        .map_err(|error| ApiError::Internal(format!("search failed: {error}")))?;
    let outcome = outcome(graph, &found, query.chars().count(), label_width);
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
                Lookup::Vertex { token, .. } => info::parents(view, *token, label_width, limit),
                Lookup::Contained { response } if limit > 0 => {
                    let span = response.span();
                    let parent = ParentInfo {
                        parent: text::token_info(graph, response.root_token().index, label_width),
                        offsets: vec![span.start.into()],
                    };
                    (vec![parent], 1)
                },
                Lookup::Contained { .. } => (Vec::new(), 1),
                _ => (Vec::new(), 0),
            };
            result.parents = Some(parents);
            result.parents_total = Some(total);
        },
    }
    Ok(result)
}

fn outcome(
    graph: &PositionedGraph,
    lookup: &Lookup,
    query_chars: usize,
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
    match lookup {
        Lookup::NotFound { unknown } => SearchOutcome::NotFound {
            unknown_chars: unknown.clone(),
        },
        Lookup::Vertex { token, .. } => SearchOutcome::Vertex {
            token: text::token_info(graph, *token, label_width),
        },
        Lookup::Contained { response } => SearchOutcome::InHost {
            host: host_of(response),
            span: span_of(response),
        },
        Lookup::Partial { response, matched } => SearchOutcome::Partial {
            host: host_of(response),
            span: span_of(response),
            matched_chars: *matched,
            query_chars,
        },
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
