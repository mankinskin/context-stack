//! `GraphEdit`: the only mutation layer of the positioned graph (insert
//! plan rev 3, §8, D8).
//!
//! Every operation changes one vertex plus the parent links of the children
//! it adds or removes, and checks strict preconditions first: a rejected
//! operation leaves the graph unchanged. There is no rollback of earlier
//! operations of the same edit (D10). It writes through the sealed raw
//! primitives of `context_trace::positioned::raw` (hidden feature `edit` of
//! context-trace, enabled only by context-insert and context-read). Open an
//! edit with [`EditExt::edit`] or [`GraphEdit::new`].
//!
//! The edit itself and its bookkeeping live here, the public operations in
//! `operations.rs`, dissolution of staged vertices in `dissolve.rs`, early
//! stabilization by fixed parent occurrences in `stable.rs`, the
//! [`Publication`] record in `publication.rs` and the [`Stage`] contract of
//! dissolution and stabilization in `stage.rs`; the store-generic checks are
//! shared with `PositionedGraph::validate` in `context_trace::positioned::check`.

mod dissolve;
mod operations;
mod publication;
mod stable;
mod stage;

pub use self::{
    dissolve::{
        Candidates,
        Removal,
        Settled,
    },
    publication::{
        Publication,
        VertexEdit,
    },
    stage::Stage,
};

use std::{
    cmp::Ordering,
    collections::{
        BTreeMap,
        BTreeSet,
    },
};

use context_trace::positioned::check::expect_vertex;
#[cfg(any(debug_assertions, feature = "test-api"))]
use context_trace::positioned::check::{
    check_overlap_closure,
    validate_vertex,
};
#[cfg(any(debug_assertions, feature = "test-api"))]
use context_trace::{
    AtomOf,
    graph::vertex::has_vertex_index::HasVertexIndex,
    positioned::{
        Navigate,
        NodeRef,
    },
};
use context_trace::{
    graph::vertex::{
        VertexId,
        wide::Wide,
    },
    positioned::{
        Composition,
        CompositionRead,
        GraphRead,
        GraphWrite,
        Occurrence,
        PositionedError,
        raw::{
            SEAL,
            VertexWrite,
        },
        VertexNode,
        VertexRead,
    },
    Token,
    TokenWidth,
};

/// `(old \ new, new \ old)`, each in its input order, by one merge over
/// two lists sorted by `(offset, width)` with unique keys (as the
/// occurrences of a [`Composition`]). Equal keys with different children
/// are one removed and one added occurrence.
pub(crate) fn diff<I: VertexId>(
    old: &[Occurrence<I>],
    new: &[Occurrence<I>],
) -> (Vec<Occurrence<I>>, Vec<Occurrence<I>>) {
    let key = |o: &Occurrence<I>| (o.offset, o.child.width);
    debug_assert!(old.windows(2).all(|p| key(&p[0]) < key(&p[1])));
    debug_assert!(new.windows(2).all(|p| key(&p[0]) < key(&p[1])));
    let (mut removed, mut added) = (Vec::new(), Vec::new());
    let (mut i, mut j) = (0, 0);
    while i < old.len() && j < new.len() {
        let (o, n) = (old[i], new[j]);
        match key(&o).cmp(&key(&n)) {
            Ordering::Less => {
                removed.push(o);
                i += 1;
            },
            Ordering::Greater => {
                added.push(n);
                j += 1;
            },
            Ordering::Equal => {
                if o != n {
                    removed.push(o);
                    added.push(n);
                }
                i += 1;
                j += 1;
            },
        }
    }
    removed.extend_from_slice(&old[i..]);
    added.extend_from_slice(&new[j..]);
    (removed, added)
}

/// Opens a [`GraphEdit`] on any store it can write.
pub trait EditExt: GraphWrite {
    /// Open an edit (see [`GraphEdit`]).
    fn edit(&mut self) -> GraphEdit<'_, Self> {
        GraphEdit::new(self)
    }
}

impl<S: GraphWrite + ?Sized> EditExt for S {}

/// Vertex-local, checked mutations of a store, written once for every
/// [`GraphWrite`] store.
pub struct GraphEdit<'g, S: GraphWrite + ?Sized> {
    graph: &'g mut S,
    created: Vec<Token<S::Index>>,
    edits: BTreeMap<S::Index, VertexEdit<S::Index>>,
    touched: BTreeSet<S::Index>,
    bumped: bool,
}

type Error<S> = PositionedError<<S as GraphRead>::Index>;

impl<'g, S: GraphWrite + ?Sized> GraphEdit<'g, S> {
    /// Open an edit on `graph`.
    pub fn new(graph: &'g mut S) -> Self {
        Self {
            graph,
            created: Vec::new(),
            edits: BTreeMap::new(),
            touched: BTreeSet::new(),
            bumped: false,
        }
    }

    /// Read access while edits are applied.
    pub fn graph(&self) -> &S {
        self.graph
    }

    fn mutate(&mut self) {
        if !self.bumped {
            self.graph.bump_generation(SEAL);
            self.bumped = true;
        }
    }

    fn vertex_mut(
        &mut self,
        index: S::Index,
    ) -> S::VertexMut<'_> {
        self.graph.vertex_mut(SEAL, index).expect("checked vertex")
    }

    /// Validate the touched vertices (debug and `test-api` builds; panics on
    /// a violation, which is a bug) and return the record.
    pub fn finish(self) -> Publication<S::Index> {
        #[cfg(any(debug_assertions, feature = "test-api"))]
        if let Err(error) = self.validate_touched() {
            panic!("GraphEdit::finish: {error}");
        }
        Publication {
            created: self.created,
            edits: self
                .edits
                .into_values()
                .filter(|edit| {
                    !edit.added.is_empty() || !edit.removed.is_empty()
                })
                .collect(),
        }
    }

    /// Width and occurrences of a composite `vertex`; `Atom` for an atom.
    fn composite(
        &self,
        vertex: S::Index,
    ) -> Result<(TokenWidth, Vec<Occurrence<S::Index>>), Error<S>> {
        let node = expect_vertex(&*self.graph, vertex)?;
        let composition = node
            .node()
            .composite()
            .ok_or(PositionedError::Atom(vertex))?;
        Ok((node.width(), composition.occurrences().collect()))
    }

    fn link(
        &mut self,
        parent: S::Index,
        occurrence: &Occurrence<S::Index>,
    ) {
        self.vertex_mut(occurrence.child.index)
            .link_parent(parent, occurrence.offset);
        self.touched.insert(occurrence.child.index);
    }

    fn unlink(
        &mut self,
        parent: S::Index,
        occurrence: &Occurrence<S::Index>,
    ) {
        self.vertex_mut(occurrence.child.index)
            .unlink_parent(parent, occurrence.offset);
        self.touched.insert(occurrence.child.index);
    }

    /// Replace the composition of `vertex` by `composition`, update links of
    /// added and removed children and record the change.
    fn recompose(
        &mut self,
        vertex: S::Index,
        old: &[Occurrence<S::Index>],
        composition: Composition<S::Index>,
    ) {
        let (removed, added) = diff(old, composition.occurrences());
        if added.is_empty() && removed.is_empty() {
            return;
        }
        self.mutate();
        self.vertex_mut(vertex)
            .set_node(VertexNode::Composite(composition));
        self.relink(vertex, removed, added);
    }

    /// After the composition of `vertex` lost `removed` and gained `added`:
    /// update the parent links of their children and record the change.
    fn relink(
        &mut self,
        vertex: S::Index,
        removed: Vec<Occurrence<S::Index>>,
        added: Vec<Occurrence<S::Index>>,
    ) {
        for occurrence in &removed {
            self.unlink(vertex, occurrence);
        }
        for occurrence in &added {
            self.link(vertex, occurrence);
        }
        self.touched.insert(vertex);
        if self.created.iter().any(|token| token.index == vertex) {
            return;
        }
        let edit = self.edits.entry(vertex).or_insert_with(|| VertexEdit {
            vertex,
            added: Vec::new(),
            removed: Vec::new(),
        });
        for occurrence in removed {
            match edit.added.iter().position(|o| *o == occurrence) {
                Some(i) => {
                    edit.added.remove(i);
                },
                None => edit.removed.push(occurrence),
            }
        }
        for occurrence in added {
            match edit.removed.iter().position(|o| *o == occurrence) {
                Some(i) => {
                    edit.removed.remove(i);
                },
                None => edit.added.push(occurrence),
            }
        }
    }

    #[cfg(any(debug_assertions, feature = "test-api"))]
    fn content(
        &self,
        vertex: S::Index,
        range: std::ops::Range<usize>,
    ) -> Vec<AtomOf<S::Kind>> {
        self.graph
            .vertex(vertex)
            .and_then(|v| v.read_interval(range.start.into()..range.end.into()))
            .expect("structurally valid interval")
    }

    /// `left` and `right` (occurrences in `owner`) agree on their overlap.
    #[cfg(any(debug_assertions, feature = "test-api"))]
    fn check_agrees(
        &self,
        owner: S::Index,
        left: Occurrence<S::Index>,
        right: Occurrence<S::Index>,
    ) -> Result<(), Error<S>> {
        let start = left.offset.0.max(right.offset.0);
        let end = left.end().0.min(right.end().0);
        if start < end
            && self.content(
                left.child.index,
                start - left.offset.0..end - left.offset.0,
            ) != self.content(
                right.child.index,
                start - right.offset.0..end - right.offset.0,
            )
        {
            return Err(PositionedError::OverlapMismatch {
                owner,
                left,
                right,
            });
        }
        Ok(())
    }

    /// Overlap agreement, overlap closure (G4) and new content (G1) of a
    /// composition about to be created as `index`.
    #[cfg(any(debug_assertions, feature = "test-api"))]
    fn check_new_content(
        &self,
        index: S::Index,
        composition: &Composition<S::Index>,
    ) -> Result<(), Error<S>> {
        let occurrences = composition.occurrences();
        for pair in occurrences.windows(2) {
            self.check_agrees(index, pair[0], pair[1])?;
        }
        check_overlap_closure(
            &*self.graph,
            index,
            occurrences.iter().copied(),
        )?;
        let mut content = Vec::with_capacity(composition.width().0);
        for occurrence in occurrences {
            let from = content.len() - occurrence.offset.0;
            content.extend(self.content(
                occurrence.child.index,
                from.min(occurrence.child.width.0)..occurrence.child.width.0,
            ));
        }
        let width = composition.width();
        for vertex in self.graph.vertices().filter(|v| v.width() == width) {
            if self.content(vertex.vertex_index(), 0..width.0) == content {
                return Err(PositionedError::DuplicateContent {
                    first: vertex.vertex_index(),
                    second: index,
                });
            }
        }
        Ok(())
    }

    /// Structure and links of every touched vertex and its children, and G4
    /// for touched compositions.
    #[cfg(any(debug_assertions, feature = "test-api"))]
    fn validate_touched(&self) -> Result<(), Error<S>> {
        let mut vertices = self.touched.clone();
        for &vertex in &self.touched {
            if let Some(composition) =
                self.graph.vertex(vertex).and_then(|v| v.node().composite())
            {
                vertices
                    .extend(composition.occurrences().map(|o| o.child.index));
            }
        }
        for vertex in vertices {
            let node = expect_vertex(&*self.graph, vertex)?;
            validate_vertex(node)?;
            if let (true, NodeRef::Composite(composition)) =
                (self.touched.contains(&vertex), node.node())
            {
                check_overlap_closure(
                    &*self.graph,
                    vertex,
                    composition.occurrences(),
                )?;
            }
        }
        Ok(())
    }
}
