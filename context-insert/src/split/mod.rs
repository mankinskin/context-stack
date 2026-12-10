//! Split graph of a positioned insertion (insert plan rev 3, §4; task 3.2).
//!
//! The root gets the span borders as split positions with a role (start or
//! end border). Top-down in decreasing `(width, index)`, every position is
//! pushed into every child occurrence that strictly contains it. Required
//! intervals are derived per vertex ([`SplitVertex::intervals`]). Read-only.

use std::{
    collections::{
        BTreeMap,
        BTreeSet,
    },
    ops::Range,
};

use crate::signals::InsertSplit;
use context_search::Response;
use context_telemetry::emit;
use context_trace::{
    AtomPosition,
    CommittedIndex,
    positioned::{
        CompositionRead,
        GraphRead,
        VertexRead,
    },
    signals::{
        slot,
        space,
    },
    Token,
    TokenWidth,
    VertexId,
    Wide,
};
use context_search::{
    DirectedKey,
    TraceCache,
};

/// Which span border(s) a split position stands for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Roles {
    /// This occurrence of the vertex contains the span start here.
    pub start: bool,
    /// This occurrence of the vertex contains the span end here.
    pub end: bool,
}

impl Roles {
    pub const START: Self = Self {
        start: true,
        end: false,
    };
    pub const END: Self = Self {
        start: false,
        end: true,
    };
    fn union(
        self,
        other: Self,
    ) -> Self {
        Self {
            start: self.start || other.start,
            end: self.end || other.end,
        }
    }
    fn contains(
        self,
        other: Self,
    ) -> bool {
        (self.start || !other.start) && (self.end || !other.end)
    }
}

/// Split positions of one vertex, relative to it (`0 < p < width`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SplitVertex {
    width: TokenWidth,
    positions: BTreeMap<AtomPosition, Roles>,
}

impl SplitVertex {
    fn new(width: TokenWidth) -> Self {
        Self {
            width,
            positions: BTreeMap::new(),
        }
    }
    fn add(
        &mut self,
        position: AtomPosition,
        roles: Roles,
    ) -> bool {
        debug_assert!(0 < *position && *position < self.width.0);
        let entry = self.positions.entry(position).or_default();
        let added = !entry.contains(roles);
        *entry = entry.union(roles);
        added
    }
    pub fn width(&self) -> TokenWidth {
        self.width
    }
    pub fn positions(&self) -> &BTreeMap<AtomPosition, Roles> {
        &self.positions
    }
    fn with_role(
        &self,
        role: fn(&Roles) -> bool,
    ) -> impl Iterator<Item = AtomPosition> + '_ {
        self.positions
            .iter()
            .filter(move |(_, roles)| role(roles))
            .map(|(&p, _)| p)
    }
    /// Required intervals (§4.3) in join order: increasing width, ties by
    /// start. The root needs only its target `[o, e)`; any other vertex
    /// the postfix `[s, w)` per start position `s`, the prefix `[0, t)` per
    /// end position `t` and the overlap `[s, t)` per pair with `s < t`.
    pub fn intervals(
        &self,
        is_root: bool,
    ) -> Vec<Range<AtomPosition>> {
        let width = AtomPosition::from(self.width);
        let starts: Vec<_> = self.with_role(|r| r.start).collect();
        let ends: Vec<_> = self.with_role(|r| r.end).collect();
        if is_root {
            let start = starts.first().copied().unwrap_or_default();
            let end = ends.first().copied().unwrap_or(width);
            return vec![start..end];
        }
        let mut intervals = BTreeSet::new();
        intervals.extend(starts.iter().map(|&s| (s, width)));
        intervals.extend(ends.iter().map(|&t| (AtomPosition::default(), t)));
        for &s in &starts {
            intervals.extend(ends.iter().filter(|&&t| s < t).map(|&t| (s, t)));
        }
        let mut intervals: Vec<_> = intervals.into_iter().collect();
        intervals.sort_by_key(|&(x, y)| (*y - *x, x));
        intervals.into_iter().map(|(x, y)| x..y).collect()
    }
}

/// Split graph of one response: split positions per vertex (§4.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SplitGraph<I: VertexId = CommittedIndex> {
    root: Token<I>,
    span: Range<AtomPosition>,
    nodes: BTreeMap<I, SplitVertex>,
    #[cfg(any(test, feature = "test-api"))]
    stats: SplitStats,
}

/// How many split positions the response paths provide (`test-api`).
#[cfg(any(test, feature = "test-api"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SplitStats {
    /// Positions of all non-root split nodes, one per (vertex, position, role).
    pub positions: usize,
    /// Of these, the positions given by a response path edge.
    pub path_positions: usize,
}

#[cfg(any(test, feature = "test-api"))]
impl SplitStats {
    /// Positions that are not on a response path edge.
    pub fn off_path(&self) -> usize {
        self.positions - self.path_positions
    }
}

/// `(child, position, role)` given by the edges of the trace cache.
pub(crate) type PathPosition<I> = (I, AtomPosition, Roles);

impl<I: VertexId> SplitGraph<I> {
    /// Split graph of a response (legacy `InitInterval::from(Response)`):
    /// [`Self::from_trace`] with the response's root, span and trace cache.
    /// `None` for an `EntireRoot` response, which has no split graph.
    pub fn from_response<G: GraphRead<Index = I> + ?Sized>(
        graph: &G,
        response: &Response<I>,
    ) -> Option<Self> {
        if response.is_entire_root() {
            return None;
        }
        Some(Self::from_trace(
            graph,
            response.root_token(),
            response.span(),
            &response.cache,
        ))
    }
    /// Seed the root with the span borders, take the positions of the
    /// traced edges below the root and propagate (§4.2). `cache` is the
    /// subgraph traced by the search: the edges of its start path (up
    /// entries) and end path (down entries).
    pub fn from_trace<G: GraphRead<Index = I> + ?Sized>(
        graph: &G,
        root: Token<I>,
        span: Range<AtomPosition>,
        cache: &TraceCache<I>,
    ) -> Self {
        debug_assert!(*span.start > 0 || *span.end < root.width.0, "EntireRoot has no split graph");
        let on_paths = traced_positions(cache, root, span.clone());

        let mut nodes = BTreeMap::new();
        nodes.insert(root.index, SplitVertex::new(root.width));
        if *span.start > 0 {
            split_at(&mut nodes, root.index, root.width, span.start, Roles::START);
        }
        if *span.end < root.width.0 {
            split_at(&mut nodes, root.index, root.width, span.end, Roles::END);
        }
        let width = |vertex: I| {
            graph.vertex(vertex).expect("vertex of the response").width()
        };
        let mut queue: BTreeSet<(TokenWidth, I)> = BTreeSet::new();
        queue.insert((root.width, root.index));
        for &(child, position, roles) in &on_paths {
            split_at(&mut nodes, child, width(child), position, roles);
            queue.insert((width(child), child));
        }

        #[cfg(debug_assertions)]
        let mut pushed: BTreeSet<(I, AtomPosition, bool)> = BTreeSet::new();
        // Children are narrower than their parents, so every vertex is
        // processed after all its parents among the split nodes.
        while let Some((_, vertex)) = queue.pop_last() {
            let composition = graph
                .vertex(vertex)
                .and_then(|v| v.node().composite())
                .expect("a split node with positions is composite");
            let positions: Vec<_> = nodes[&vertex]
                .positions
                .iter()
                .map(|(&p, &r)| (p, r))
                .collect();
            for (position, roles) in positions {
                for occurrence in composition.crossing(position) {
                    let child = occurrence.child;
                    let inner = position - *occurrence.offset;
                    split_at(&mut nodes, child.index, child.width, inner, roles);
                    queue.insert((child.width, child.index));
                    #[cfg(debug_assertions)]
                    {
                        if roles.start {
                            pushed.insert((child.index, inner, true));
                        }
                        if roles.end {
                            pushed.insert((child.index, inner, false));
                        }
                    }
                }
            }
        }
        #[cfg(debug_assertions)]
        for &(child, position, roles) in &on_paths {
            debug_assert!(
                pushed.contains(&(child, position, roles.start)),
                "traced edge to {child:?} at {position} is not a split edge",
            );
        }

        Self {
            root,
            #[cfg(any(test, feature = "test-api"))]
            stats: SplitStats {
                positions: nodes
                    .iter()
                    .filter(|(v, _)| **v != root.index)
                    .flat_map(|(_, node)| node.positions.values())
                    .map(|roles| roles.start as usize + roles.end as usize)
                    .sum(),
                path_positions: on_paths
                    .iter()
                    .collect::<BTreeSet<_>>()
                    .len(),
            },
            span,
            nodes,
        }
    }
    pub fn root(&self) -> Token<I> {
        self.root
    }
    pub fn span(&self) -> Range<AtomPosition> {
        self.span.clone()
    }
    pub fn nodes(&self) -> &BTreeMap<I, SplitVertex> {
        &self.nodes
    }
    pub fn node(
        &self,
        vertex: I,
    ) -> Option<&SplitVertex> {
        self.nodes.get(&vertex)
    }
    /// Split nodes in join order: increasing `(width, index)`.
    pub fn bottom_up(&self) -> Vec<(I, &SplitVertex)> {
        let mut nodes: Vec<_> = self.nodes.iter().map(|(&v, node)| (v, node)).collect();
        nodes.sort_by_key(|(v, node)| (node.width, *v));
        nodes
    }
    /// Required intervals of `vertex` ([`SplitVertex::intervals`]).
    pub fn intervals(
        &self,
        vertex: I,
    ) -> Vec<Range<AtomPosition>> {
        self.nodes
            .get(&vertex)
            .map(|node| node.intervals(vertex == self.root.index))
            .unwrap_or_default()
    }
    #[cfg(any(test, feature = "test-api"))]
    pub fn stats(&self) -> SplitStats {
        self.stats
    }
}

/// Add a split position to `vertex`, creating its node.
fn split_at<I: VertexId>(
    nodes: &mut BTreeMap<I, SplitVertex>,
    vertex: I,
    width: TokenWidth,
    position: AtomPosition,
    roles: Roles,
) {
    let added = nodes
        .entry(vertex)
        .or_insert_with(|| SplitVertex::new(width))
        .add(position, roles);
    if added {
        emit!(InsertSplit {
            vertex: slot(vertex),
            space: space(vertex),
            offset: position.0,
        });
    }
}

/// Split positions given by the traced edges (R4, R5): walk the cache from
/// the root, up entries from the span start (start path), down entries from
/// the span end (end path). A child's position is its parent's minus the
/// edge offset; the key positions only identify entries (down keys are
/// clamped to the match start and do not give offsets). The walk stops at
/// the leaf, which has the border on its own border.
pub(crate) fn traced_positions<I: VertexId>(
    cache: &TraceCache<I>,
    root: Token<I>,
    span: Range<AtomPosition>,
) -> Vec<PathPosition<I>> {
    fn walk<I: VertexId>(
        cache: &TraceCache<I>,
        key: &DirectedKey<I>,
        position: AtomPosition,
        roles: Roles,
        out: &mut Vec<PathPosition<I>>,
    ) {
        let Some(entry) = cache.get(key) else {
            return;
        };
        for (child, &offset) in &entry.bottom {
            debug_assert!(offset <= position, "traced child {child:?} starts after the border");
            let inner = position - *offset;
            let width = AtomPosition::from(child.index.width);
            debug_assert!(inner <= width, "traced child {child:?} ends before the border");
            if *inner == 0 || inner == width {
                continue;
            }
            out.push((child.index.index, inner, roles));
            walk(cache, child, inner, roles, out);
        }
    }
    let mut out = Vec::new();
    let Some(entry) = cache.get_vertex(root) else {
        return out;
    };
    let mut entries: Vec<(DirectedKey<I>, AtomPosition, Roles)> = Vec::new();
    entries.extend(
        entry
            .bottom_up
            .keys()
            .map(|&p| (DirectedKey::up(root, p), span.start, Roles::START)),
    );
    entries.extend(
        entry
            .top_down
            .keys()
            .map(|&p| (DirectedKey::down(root, p), span.end, Roles::END)),
    );
    for (key, border, roles) in entries {
        walk(cache, &key, border, roles, &mut out);
    }
    out
}
