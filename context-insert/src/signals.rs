//! Signals of positioned insertion (target `context::insert`).
//!
//! Vertex fields are slots in their [`Space`], as in `context::search`.

use context_telemetry::signals;
use context_trace::signals::Space;

signals! {
    /// A split position was added to `vertex`, at `offset` from its start.
    #[signal(name = "insert.split", target = "context::insert", level = TRACE)]
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct InsertSplit {
        pub vertex: usize,
        #[cfg_attr(feature = "ts", ts(type = "\"stage\" | \"committed\""))]
        pub space: Space,
        pub offset: usize,
    }

    /// `parent` was created from `children` pieces.
    #[signal(name = "insert.join", target = "context::insert", level = TRACE)]
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct InsertJoin {
        pub parent: usize,
        #[cfg_attr(feature = "ts", ts(type = "\"stage\" | \"committed\""))]
        pub space: Space,
        pub children: usize,
    }
}
