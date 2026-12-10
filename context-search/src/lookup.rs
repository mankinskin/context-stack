//! Classify the result of searching a query in a positioned graph.

use context_trace::{
    VertexIndex,
    positioned::{
        GraphRead,
        PositionedGraph,
    },
};

use crate::{
    Find,
    Response,
    SearchError,
};

/// Classification of a query against a positioned graph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lookup {
    /// Empty query, or chars that are no atom of the graph.
    NotFound {
        unknown: Vec<char>,
    },
    /// The query is exactly this vertex (`response` is `None` for a
    /// single-atom query the search does not search beyond).
    Vertex {
        token: VertexIndex,
        response: Option<Response>,
    },
    /// The query is a proper part of `response.root_token()`.
    Contained {
        response: Response,
    },
    /// Only the first `matched` chars of the query matched.
    Partial {
        response: Response,
        matched: usize,
    },
}

impl Lookup {
    /// The positioned response, if searching found one.
    pub fn response(&self) -> Option<&Response> {
        match self {
            Self::NotFound { .. } => None,
            Self::Vertex { response, .. } => response.as_ref(),
            Self::Contained { response } | Self::Partial { response, .. } => Some(response),
        }
    }
}

/// Classify a query against a positioned graph.
pub fn lookup(
    graph: &PositionedGraph,
    query: &str,
) -> Result<Lookup, SearchError> {
    let _span = tracing::debug_span!(
        target: "context::search",
        "lookup",
        chars = query.chars().count(),
    )
    .entered();
    let mut unknown = Vec::new();
    for c in query.chars() {
        if graph.atom(&c).is_none() && !unknown.contains(&c) {
            unknown.push(c);
        }
    }
    if query.is_empty() || !unknown.is_empty() {
        return Ok(Lookup::NotFound { unknown });
    }
    let response = match graph.find_ancestor(query.chars()) {
        Ok(response) => response,
        Err(SearchError::SingleIndex(token)) => {
            return Ok(Lookup::Vertex {
                token: token.index,
                response: None,
            });
        },
        Err(SearchError::EmptyPatterns) => {
            return Ok(Lookup::NotFound {
                unknown: Vec::new(),
            });
        },
        Err(error) => return Err(error),
    };
    Ok(if response.query_exhausted() && response.is_entire_root() {
        Lookup::Vertex {
            token: response.root_token().index,
            response: Some(response),
        }
    } else if response.query_exhausted() {
        Lookup::Contained { response }
    } else {
        let matched: usize = response.checkpoint_position().into();
        let start: usize = response.query_start().into();
        Lookup::Partial {
            response,
            matched: matched - start,
        }
    })
}
