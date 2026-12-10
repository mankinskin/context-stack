//! Mapping of commands to the algorithm, render and format crates.
//!
//! `read` runs the reader over inputs; queries call `context-render`
//! (`search`, `info`, `render`) and `context-format` (`export`, `import`)
//! on a [`GraphView`](context_render::GraphView) of the open graph.

pub(crate) mod read;

use context_api::{
    error::ApiError,
    types::{
        Limits,
        SearchResult,
        SearchView,
    },
};
use context_render::{
    GraphView,
    search::search_result,
};
use context_search::lookup;

pub(crate) fn search(
    view: &GraphView<'_>,
    query: &str,
    search_view: SearchView,
    limits: &Limits,
) -> Result<SearchResult, ApiError> {
    let found = lookup(view.graph, query)
        .map_err(|error| ApiError::Internal(format!("search failed: {error}")))?;
    Ok(search_result(view, query, &found, search_view, limits))
}
