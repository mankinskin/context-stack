//! Signals of positioned search (target `context::search`).
//!
//! Vertex fields are slots in their [`Space`]: an atom of a committed graph
//! is `committed`, a vertex created in a read's stage is `stage`.

use context_telemetry::signals;
use context_trace::signals::Space;

signals! {
    /// A search starts at the vertex of its first query token.
    #[signal(name = "search.start", target = "context::search", level = DEBUG)]
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct SearchStart {
        pub atom: usize,
        #[cfg_attr(feature = "ts", ts(type = "\"stage\" | \"committed\""))]
        pub space: Space,
    }

    /// The climb found `child` at `offset` in `parent`.
    #[signal(name = "search.parent", target = "context::search", level = TRACE)]
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct SearchParent {
        pub child: usize,
        #[cfg_attr(feature = "ts", ts(type = "\"stage\" | \"committed\""))]
        pub child_space: Space,
        pub parent: usize,
        #[cfg_attr(feature = "ts", ts(type = "\"stage\" | \"committed\""))]
        pub parent_space: Space,
        pub offset: usize,
    }

    /// The graph leaf at `offset` in `parent` is compared with the query
    /// leaf at `query_pos`; `equal` if they are the same token.
    #[signal(name = "search.compare", target = "context::search", level = TRACE)]
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct SearchCompare {
        pub parent: usize,
        #[cfg_attr(feature = "ts", ts(type = "\"stage\" | \"committed\""))]
        pub parent_space: Space,
        pub offset: usize,
        pub query_pos: usize,
        pub equal: bool,
    }

    /// The search ended: `start..end` of `root` matched.
    #[signal(name = "search.match", target = "context::search", level = DEBUG)]
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct SearchMatch {
        pub root: usize,
        #[cfg_attr(feature = "ts", ts(type = "\"stage\" | \"committed\""))]
        pub root_space: Space,
        pub start: usize,
        pub end: usize,
    }
}
