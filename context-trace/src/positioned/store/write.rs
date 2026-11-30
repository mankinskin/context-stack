//! Sealed write primitives behind `GraphEdit` (staging plan §3.5).

use super::GraphRead;

/// Raw write primitives (staging plan §3.5). Every method takes a
/// [`Seal`](raw::Seal). Without the hidden feature `edit` the module is
/// private to `context-trace`, so other crates can neither name, implement
/// nor call the primitives, even through a [`GraphWrite`] bound. With `edit`
/// (enabled only by `context-insert` and `context-read`, guard
/// `only_insertion_and_the_reader_enable_the_edit_feature`) it is exported
/// as `context_trace::positioned::raw`: the seal then proves being inside
/// context-trace, context-insert or context-read (crate ownership plan E1).
/// Only those crates write, so without `edit` parts of it are unused here.
#[cfg_attr(not(feature = "edit"), allow(dead_code))]
pub mod raw {
    use super::GraphRead;
    use crate::{
        AtomOf,
        AtomPosition,
        GraphKind,
        TokenWidth,
        graph::vertex::{
            StageIndex,
            VertexId,
        },
        positioned::model::{
            Composition,
            MaximalDelta,
            Occurrence,
            VertexNode,
        },
    };

    /// Proof of being inside `context-trace` (or, with feature `edit`,
    /// `context-insert` or `context-read`).
    #[derive(Clone, Copy, Debug)]
    pub struct Seal(pub(crate) ());

    pub const SEAL: Seal = Seal(());

    pub trait Write: GraphRead {
        type VertexMut<'a>: VertexWrite<Kind = Self::Kind, Index = Self::Index>
        where
            Self: 'a;
        fn vertex_mut(
            &mut self,
            seal: Seal,
            index: Self::Index,
        ) -> Option<Self::VertexMut<'_>>;
        /// The index the next [`Self::push`] returns.
        fn next_index(
            &self,
            seal: Seal,
        ) -> Self::Index;
        /// A new parentless vertex (staged inside a stage).
        fn push(
            &mut self,
            seal: Seal,
            node: VertexNode<AtomOf<Self::Kind>, Self::Index>,
            width: TokenWidth,
        ) -> Self::Index;
        fn register_atom(
            &mut self,
            seal: Seal,
            value: AtomOf<Self::Kind>,
            index: Self::Index,
        );
        fn bump_generation(
            &mut self,
            seal: Seal,
        );
    }

    /// Removal of staged vertices (stages only).
    pub trait Remove: Write {
        /// Remove the unstable staged vertex `index`, which has no parent
        /// links and whose children no longer link to it (checked by
        /// `GraphEdit`). Its slot becomes a hole: no other vertex moves and
        /// the slot is never reused.
        fn remove(
            &mut self,
            seal: Seal,
            index: StageIndex,
        );
    }

    impl<T: Remove + ?Sized> Remove for &mut T {
        fn remove(
            &mut self,
            seal: Seal,
            index: StageIndex,
        ) {
            (**self).remove(seal, index)
        }
    }

    /// Stability marks of staged vertices (cheap stabilization plan 20261126).
    pub trait Stabilize: Remove {
        /// Mark the unstable staged vertex `index` stable (a flag on the
        /// vertex; nothing moves). [`Remove::remove`] panics on a stable
        /// vertex.
        fn stabilize(
            &mut self,
            seal: Seal,
            index: StageIndex,
        );
    }

    impl<T: Stabilize + ?Sized> Stabilize for &mut T {
        fn stabilize(
            &mut self,
            seal: Seal,
            index: StageIndex,
        ) {
            (**self).stabilize(seal, index)
        }
    }

    /// Write handle of one vertex.
    pub trait VertexWrite {
        type Kind: GraphKind;
        type Index: VertexId;
        fn set_node(
            &mut self,
            node: VertexNode<AtomOf<Self::Kind>, Self::Index>,
        );
        fn set_width(
            &mut self,
            width: TokenWidth,
        );
        /// Grow the composite vertex by `occurrence` in place (strict
        /// preconditions, checked: the vertex is composite and
        /// `0 < occurrence.offset ≤ width < occurrence.end()`; panics
        /// otherwise). Drops the tail occurrences contained in
        /// `occurrence`, pushes it, sets the width to `occurrence.end()`
        /// and returns the dropped occurrences ([`extend_node`]). Parent
        /// links are not touched.
        fn extend_composition(
            &mut self,
            occurrence: Occurrence<Self::Index>,
        ) -> Vec<Occurrence<Self::Index>>;
        /// Apply `delta` ([`maximal_delta`](crate::positioned::maximal_delta),
        /// computed on this vertex's current composition) in place
        /// ([`splice`]; panics if the vertex is an atom or `delta` does not
        /// fit). The width is unchanged; parent links are not touched.
        fn splice_composition(
            &mut self,
            delta: &MaximalDelta<Self::Index>,
        );
        fn link_parent(
            &mut self,
            parent: Self::Index,
            offset: AtomPosition,
        );
        fn unlink_parent(
            &mut self,
            parent: Self::Index,
            offset: AtomPosition,
        );
        #[cfg(debug_assertions)]
        fn set_label(
            &mut self,
            label: String,
        );
    }

    /// [`VertexWrite::extend_composition`] on the stored `node` and
    /// `width` of one vertex.
    pub fn extend_node<A, I: VertexId>(
        node: &mut VertexNode<A, I>,
        width: &mut TokenWidth,
        occurrence: Occurrence<I>,
    ) -> Vec<Occurrence<I>> {
        let VertexNode::Composite(composition) = node else {
            panic!("tail extension of an atom");
        };
        assert_eq!(
            composition.width(),
            *width,
            "width out of sync with the composition"
        );
        let dropped = composition.extend_tail(occurrence);
        *width = TokenWidth(occurrence.end().0);
        dropped
    }

    /// [`VertexWrite::splice_composition`] on a stored composition.
    pub fn splice<I: VertexId>(
        composition: &mut Composition<I>,
        delta: &MaximalDelta<I>,
    ) {
        composition.splice(delta);
    }

    /// [`VertexWrite::splice_composition`] on the stored `node` of one
    /// vertex.
    pub fn splice_node<A, I: VertexId>(
        node: &mut VertexNode<A, I>,
        delta: &MaximalDelta<I>,
    ) {
        let VertexNode::Composite(composition) = node else {
            panic!("composition splice on an atom");
        };
        composition.splice(delta);
    }

    impl<T: Write + ?Sized> Write for &mut T {
        type VertexMut<'a>
            = T::VertexMut<'a>
        where
            Self: 'a;
        fn vertex_mut(
            &mut self,
            seal: Seal,
            index: Self::Index,
        ) -> Option<Self::VertexMut<'_>> {
            (**self).vertex_mut(seal, index)
        }
        fn next_index(
            &self,
            seal: Seal,
        ) -> Self::Index {
            (**self).next_index(seal)
        }
        fn push(
            &mut self,
            seal: Seal,
            node: VertexNode<AtomOf<Self::Kind>, Self::Index>,
            width: TokenWidth,
        ) -> Self::Index {
            (**self).push(seal, node, width)
        }
        fn register_atom(
            &mut self,
            seal: Seal,
            value: AtomOf<Self::Kind>,
            index: Self::Index,
        ) {
            (**self).register_atom(seal, value, index)
        }
        fn bump_generation(
            &mut self,
            seal: Seal,
        ) {
            (**self).bump_generation(seal)
        }
    }
}

/// A store `GraphEdit` can write. Implemented for every store with the
/// sealed raw primitives; the primitives themselves stay unnameable outside
/// `context-trace` without feature `edit`.
pub trait GraphWrite: GraphRead + raw::Write {}
impl<T: raw::Write + ?Sized> GraphWrite for T {}
