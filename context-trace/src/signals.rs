//! Vertex-local changes to the positioned graph (target `context::graph`).

use context_telemetry::{
    Field,
    FieldValue,
    signals,
};
use tracing::field::Value;

use crate::VertexId;

/// Index namespace: a committed slot or a slot in the current stage.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Space {
    Stage,
    Committed,
}

impl FieldValue for Space {
    fn as_value(&self) -> impl Value {
        match self {
            Self::Stage => "stage",
            Self::Committed => "committed",
        }
    }

    fn parse(field: &Field) -> Option<Self> {
        match field.as_str()? {
            "stage" => Some(Self::Stage),
            "committed" => Some(Self::Committed),
            _ => None,
        }
    }
}

/// The slot of an index in its space (committed index or staged slot).
pub fn slot(index: impl VertexId) -> usize {
    if let Some(index) = index.committed() {
        index.0
    } else {
        index.staged().expect("stage index").slot()
    }
}

/// The space of an index.
pub fn space(index: impl VertexId) -> Space {
    if index.committed().is_some() {
        Space::Committed
    } else {
        Space::Stage
    }
}

signals! {
    /// An atom added directly to the committed graph.
    #[signal(name = "graph.atom", target = "context::graph", level = TRACE)]
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct GraphAtom {
        pub index: usize,
        pub char: String,
    }

    /// A composite vertex with its initial width, after its first child links.
    #[signal(name = "graph.vertex", target = "context::graph", level = TRACE)]
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct GraphVertex {
        pub index: usize,
        pub width: usize,
        #[cfg_attr(feature = "ts", ts(type = "\"stage\" | \"committed\""))]
        pub space: Space,
    }

    /// One child occurrence added (`linked`) or removed. In an overlay the
    /// edit stays staged, even when both endpoints are committed indices.
    #[signal(name = "graph.child", target = "context::graph", level = TRACE)]
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct GraphChild {
        pub parent: usize,
        #[cfg_attr(feature = "ts", ts(type = "\"stage\" | \"committed\""))]
        pub parent_space: Space,
        pub offset: usize,
        pub child: usize,
        #[cfg_attr(feature = "ts", ts(type = "\"stage\" | \"committed\""))]
        pub child_space: Space,
        pub linked: bool,
        pub overlay: bool,
    }

    /// A discarded or dissolved vertex. Its child links are already gone.
    #[signal(name = "graph.removed", target = "context::graph", level = TRACE)]
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct GraphRemoved {
        pub index: usize,
        #[cfg_attr(feature = "ts", ts(type = "\"stage\" | \"committed\""))]
        pub space: Space,
    }

    /// A staged vertex was made stable.
    #[signal(name = "graph.stable", target = "context::graph", level = TRACE)]
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct GraphStable {
        pub index: usize,
    }

    /// One stage-to-committed mapping. A record with both fields absent
    /// ends the commit, even when there were no live staged vertices.
    #[signal(name = "graph.commit", target = "context::graph", level = TRACE)]
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct GraphCommit {
        #[cfg_attr(feature = "ts", ts(optional))]
        pub stage: Option<usize>,
        #[cfg_attr(feature = "ts", ts(optional))]
        pub committed: Option<usize>,
    }
}
