//! Bottom-up join of a positioned insertion (insert plan rev 3, §5; task
//! 3.3).
//!
//! Split nodes are joined in increasing `(width, index)`, so children come
//! before parents; inside a node its required intervals in increasing width.
//! An interval inside a child resolves to that child or to the child's
//! interval token; otherwise a new token is created from the maximal pieces.
//! Each node finally gets its new tokens through one `add_occurrences`.

use std::{
    collections::BTreeMap,
    ops::Range,
};

use crate::{
    edit::GraphEdit,
    signals::InsertJoin,
};
use context_telemetry::emit;
use context_trace::{
    AtomPosition,
    positioned::{
        CompositionRead,
        GraphWrite,
        maximal,
        Occurrence,
        PositionedError,
        VertexRead,
    },
    signals::{
        slot,
        space,
    },
    Token,
    VertexId,
};

use crate::split::SplitGraph;

/// Resolved intervals of this insertion: `(vertex, start, end) → token`.
type Resolved<I> = BTreeMap<(I, AtomPosition, AtomPosition), Token<I>>;

/// Create every required token of `split` through `edit` and add the new
/// tokens to their split nodes. Returns the target token `N` (created last).
pub fn join<S: GraphWrite + ?Sized>(
    edit: &mut GraphEdit<'_, S>,
    split: &SplitGraph<S::Index>,
) -> Result<Token<S::Index>, PositionedError<S::Index>> {
    let mut resolved = Resolved::new();
    #[cfg(debug_assertions)]
    let mut composed: Vec<Vec<Occurrence<S::Index>>> = Vec::new();
    for (vertex, _) in split.bottom_up() {
        let intervals = split.intervals(vertex);
        let occurrences = window(edit, vertex, &intervals);
        let mut own: Vec<Occurrence<S::Index>> = Vec::new();
        for interval in intervals {
            let token = match inside_child(&occurrences, &interval) {
                Some(child) => resolve_in_child(&resolved, child, &interval),
                None => {
                    let pieces = pieces(&resolved, &occurrences, &own, &interval);
                    let composition = maximal(pieces);
                    debug_assert!(
                        composition.len() >= 2,
                        "J3: interval {interval:?} of {vertex:?} has fewer than 2 pieces",
                    );
                    #[cfg(debug_assertions)]
                    {
                        debug_assert!(
                            !composed.contains(&composition),
                            "J2: composition {composition:?} created twice",
                        );
                        composed.push(composition.clone());
                    }
                    let children = composition.len();
                    let token = edit.create(composition)?;
                    emit!(InsertJoin {
                        parent: slot(token.index),
                        space: space(token.index),
                        children,
                    });
                    own.push(Occurrence::new(interval.start, token));
                    token
                },
            };
            resolved.insert((vertex, interval.start, interval.end), token);
        }
        if !own.is_empty() {
            edit.add_occurrences(vertex, own)?;
        }
    }
    let span = split.span();
    Ok(resolved[&(split.root().index, span.start, span.end)])
}

/// The occurrences of `vertex` meeting the span of `intervals`, read
/// before its own new tokens are added: every child that contains or
/// crosses one of the intervals (O(log k + window), not the whole
/// composition of a growing root).
fn window<S: GraphWrite + ?Sized>(
    edit: &GraphEdit<'_, S>,
    vertex: S::Index,
    intervals: &[Range<AtomPosition>],
) -> Vec<Occurrence<S::Index>> {
    let Some(start) = intervals.iter().map(|i| i.start).min() else {
        return Vec::new();
    };
    let end = intervals.iter().map(|i| i.end).max().unwrap_or(start);
    let composition = edit
        .graph()
        .vertex(vertex)
        .and_then(|v| v.node().composite())
        .expect("split node is composite");
    // Closed bounds: also the children touching the span, so that the
    // first containing child is found as in the whole composition.
    let first = composition.partition_point(|o| o.end() < start);
    let last = composition.partition_point(|o| o.offset <= end);
    (first..last.max(first))
        .map(|k| composition.get(k).expect("index below len"))
        .collect()
}

/// The occurrence containing `interval`, if any (§5.2 step 1). J1: an
/// interval in no child is not a vertex, so only those are composed.
fn inside_child<'o, I: VertexId>(
    occurrences: &'o [Occurrence<I>],
    interval: &Range<AtomPosition>,
) -> Option<&'o Occurrence<I>> {
    occurrences
        .iter()
        .find(|o| o.offset <= interval.start && interval.end <= o.end())
}

/// The token of the part `range` (relative to `child`) of an original
/// child: the child itself or its resolved interval token.
fn child_part<I: VertexId>(
    resolved: &Resolved<I>,
    child: Token<I>,
    range: Range<AtomPosition>,
) -> Token<I> {
    if *range.start == 0 && *range.end == child.width.0 {
        return child;
    }
    *resolved
        .get(&(child.index, range.start, range.end))
        .unwrap_or_else(|| {
            panic!("child {child:?} has no resolved interval {range:?}")
        })
}

fn resolve_in_child<I: VertexId>(
    resolved: &Resolved<I>,
    child: &Occurrence<I>,
    interval: &Range<AtomPosition>,
) -> Token<I> {
    let a = *child.offset;
    child_part(resolved, child.child, interval.start - a..interval.end - a)
}

/// Pieces of `interval`, relative to its start (§5.2 step 2): children
/// inside it, the resolved parts of children crossing its borders and the
/// vertex's own new tokens inside it.
fn pieces<I: VertexId>(
    resolved: &Resolved<I>,
    occurrences: &[Occurrence<I>],
    own: &[Occurrence<I>],
    interval: &Range<AtomPosition>,
) -> Vec<Occurrence<I>> {
    let (x, y) = (interval.start, interval.end);
    let mut pieces = Vec::new();
    for occurrence in occurrences {
        let (a, end) = (occurrence.offset, occurrence.end());
        let (lo, hi) = (x.max(a), y.min(end));
        if lo >= hi {
            continue;
        }
        let token = child_part(resolved, occurrence.child, lo - *a..hi - *a);
        pieces.push(Occurrence::new(lo - *x, token));
    }
    pieces.extend(
        own.iter()
            .filter(|o| x <= o.offset && o.end() <= y)
            .map(|o| Occurrence::new(o.offset - *x, o.child)),
    );
    pieces
}
