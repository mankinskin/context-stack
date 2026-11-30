//! The public operations of [`GraphEdit`]: atoms, new composites, added
//! occurrences and extension of staged vertices.

#[cfg(any(debug_assertions, feature = "test-api"))]
use context_trace::positioned::{
    CompositionRead,
    MaximalDelta,
    check::check_overlap_closure,
    maximal,
};
#[cfg(debug_assertions)]
use context_trace::positioned::check::composed_label;
use super::{
    Error,
    GraphEdit,
};
use context_trace::positioned::check::{
    check_child,
    expect_vertex,
};
use context_trace::{
    AtomOf,
    graph::vertex::{
        has_vertex_index::ToToken,
        wide::Wide,
    },
    positioned::{
        Composition,
        CompositionError,
        GraphRead,
        GraphWrite,
        maximal_delta,
        Occurrence,
        PositionedError,
        raw::{
            SEAL,
            VertexWrite,
            Write as _,
        },
        VertexNode,
        VertexRead,
        VertexState,
    },
    Token,
    TokenWidth,
};

impl<'g, S: GraphWrite + ?Sized> GraphEdit<'g, S> {
    /// The existing atom vertex for `value`, or a new one (a mutation).
    pub fn atom(
        &mut self,
        value: AtomOf<S::Kind>,
    ) -> Token<S::Index> {
        if let Some(atom) = self.graph.atom(&value) {
            return atom.to_token();
        }
        self.mutate();
        let index =
            self.graph
                .push(SEAL, VertexNode::Atom(value), TokenWidth(1));
        #[cfg(debug_assertions)]
        self.vertex_mut(index).set_label(value.to_string());
        self.graph.register_atom(SEAL, value, index);
        let token = Token::new(index, 1);
        self.created.push(token);
        self.touched.insert(index);
        token
    }

    /// A new composite vertex with the complete composition `occurrences`;
    /// its children gain parent links.
    ///
    /// Rejects malformed compositions ([`Composition::new`]) and unknown
    /// children or width mismatches. Debug and `test-api` builds also reject
    /// existing content (G1), overlap disagreement and overlaps that are not
    /// vertices (G4).
    pub fn create(
        &mut self,
        occurrences: Vec<Occurrence<S::Index>>,
    ) -> Result<Token<S::Index>, Error<S>> {
        let composition = Composition::new(occurrences).map_err(|error| {
            PositionedError::Composition { owner: None, error }
        })?;
        for occurrence in composition.occurrences() {
            check_child(&*self.graph, occurrence)?;
        }
        let index = self.graph.next_index(SEAL);
        #[cfg(any(debug_assertions, feature = "test-api"))]
        self.check_new_content(index, &composition)?;

        self.mutate();
        let width = composition.width();
        #[cfg(debug_assertions)]
        let label = composed_label(
            &*self.graph,
            composition.occurrences().iter().copied(),
        );
        for occurrence in composition.occurrences() {
            self.link(index, occurrence);
        }
        let pushed =
            self.graph
                .push(SEAL, VertexNode::Composite(composition), width);
        debug_assert_eq!(pushed, index);
        #[cfg(debug_assertions)]
        self.vertex_mut(index).set_label(label);
        let token = Token::new(index, width);
        self.created.push(token);
        self.touched.insert(index);
        Ok(token)
    }

    /// `comp(vertex) := maximal(comp(vertex) ∪ added)`. Occurrences contained
    /// in added ones lose their link to `vertex`.
    ///
    /// Each added occurrence must start inside `vertex` (`OutsideVertex`)
    /// and end within it (`WidthChange`). Debug and `test-api` builds also
    /// check that each added token equals `vertex` at its offset
    /// (`OverlapMismatch` against the whole vertex) and G4 for the result.
    /// `Atom` if `vertex` is an atom.
    ///
    /// A local edit: the net change is computed in the window the added
    /// occurrences touch ([`maximal_delta`]) and spliced in place after all
    /// checks; debug and `test-api` builds compare it with the rebuild
    /// `maximal(old ∪ added)` and its [`diff`](super::diff).
    pub fn add_occurrences(
        &mut self,
        vertex: S::Index,
        added: Vec<Occurrence<S::Index>>,
    ) -> Result<(), Error<S>> {
        let delta = {
            let node = expect_vertex(&*self.graph, vertex)?;
            let composition = node
                .node()
                .composite()
                .ok_or(PositionedError::Atom(vertex))?;
            let width = node.width();
            for occurrence in &added {
                if occurrence.offset.0 >= width.0 {
                    return Err(PositionedError::OutsideVertex {
                        vertex,
                        occurrence: *occurrence,
                    });
                }
                if occurrence.end().0 > width.0 {
                    return Err(PositionedError::WidthChange { vertex });
                }
                check_child(&*self.graph, occurrence)?;
            }
            maximal_delta(composition, &added)
        };
        #[cfg(any(debug_assertions, feature = "test-api"))]
        let expected = self.rebuilt(vertex, &added, &delta)?;
        let delta = delta.map_err(|error| PositionedError::Composition {
            owner: Some(vertex),
            error,
        })?;
        #[cfg(any(debug_assertions, feature = "test-api"))]
        {
            let whole = Occurrence::new(
                0,
                Token::new(vertex, expected.width()),
            );
            for occurrence in &added {
                self.check_agrees(vertex, whole, *occurrence)?;
            }
            check_overlap_closure(
                &*self.graph,
                vertex,
                expected.occurrences().iter().copied(),
            )?;
        }
        if delta.is_empty() {
            return Ok(());
        }
        self.mutate();
        self.vertex_mut(vertex).splice_composition(&delta);
        #[cfg(any(debug_assertions, feature = "test-api"))]
        assert!(
            self.graph
                .vertex(vertex)
                .and_then(|v| v.node().composite())
                .is_some_and(|c| c.occurrences().eq(
                    expected.occurrences().iter().copied()
                )),
            "spliced composition differs from the rebuild"
        );
        let (removed, inserted) = delta.into_changes();
        self.relink(vertex, removed, inserted);
        Ok(())
    }

    /// The rebuild `maximal(old ∪ added)` that [`Self::add_occurrences`]
    /// must agree with: the same error, or the same composition with the
    /// changes of `delta` as its [`diff`](super::diff) (panics otherwise,
    /// a bug).
    #[cfg(any(debug_assertions, feature = "test-api"))]
    fn rebuilt(
        &self,
        vertex: S::Index,
        added: &[Occurrence<S::Index>],
        delta: &Result<MaximalDelta<S::Index>, CompositionError<S::Index>>,
    ) -> Result<Composition<S::Index>, Error<S>> {
        let (_, old) = self.composite(vertex)?;
        let mut union = old.clone();
        union.extend_from_slice(added);
        let rebuilt = Composition::new(maximal(union));
        match (&rebuilt, delta) {
            (Ok(composition), Ok(delta)) => assert_eq!(
                super::diff(&old, composition.occurrences()),
                (delta.removed().to_vec(), delta.inserted().to_vec()),
                "maximal_delta differs from the rebuild"
            ),
            (Err(expected), Err(error)) => assert_eq!(
                expected, error,
                "maximal_delta rejects differently from the rebuild"
            ),
            _ => panic!(
                "maximal_delta {delta:?} disagrees with the rebuild {rebuilt:?}"
            ),
        }
        rebuilt.map_err(|error| PositionedError::Composition {
            owner: Some(vertex),
            error,
        })
    }

    /// `comp(vertex) := maximal(comp(vertex) ∪ {occurrence})` with the width
    /// growing to `occurrence.end()`; returns the new token of `vertex`.
    ///
    /// Only for staged vertices (`NotStaged`; the content of committed
    /// vertices is immutable, staging plan §2.1) without parents
    /// (`HasParents`): on the committed store `extend` is always rejected.
    /// `occurrence`
    /// must start at or before the end of `vertex` and reach beyond it
    /// (`OutsideVertex`). Debug and `test-api` builds also check that the
    /// occurrence agrees with `vertex` on their overlap (`OverlapMismatch`)
    /// and G4 for the result. `Atom` if `vertex` is an atom.
    pub fn extend(
        &mut self,
        vertex: S::Index,
        occurrence: Occurrence<S::Index>,
    ) -> Result<Token<S::Index>, Error<S>> {
        let width = {
            let node = expect_vertex(&*self.graph, vertex)?;
            if node.node().composite().is_none() {
                return Err(PositionedError::Atom(vertex));
            }
            if node.state() != VertexState::Staged {
                return Err(PositionedError::NotStaged(vertex));
            }
            if node.parents().next().is_some() {
                return Err(PositionedError::HasParents(vertex));
            }
            node.width()
        };
        if occurrence.offset.0 > width.0 || occurrence.end().0 <= width.0 {
            return Err(PositionedError::OutsideVertex { vertex, occurrence });
        }
        check_child(&*self.graph, &occurrence)?;
        // `occurrence` would contain every old occurrence: the union's
        // maximal cover is `occurrence` alone, which `Composition::new`
        // rejects.
        if occurrence.offset.0 == 0 {
            return Err(PositionedError::Composition {
                owner: Some(vertex),
                error: CompositionError::TooFew,
            });
        }
        // The union path the in-place write must agree with.
        #[cfg(any(debug_assertions, feature = "test-api"))]
        let expected = {
            let (_, mut union) = self.composite(vertex)?;
            union.push(occurrence);
            let composition = Composition::new(maximal(union))
                .expect("a checked tail extension is a composition");
            let whole = Occurrence::new(0, Token::new(vertex, width));
            self.check_agrees(vertex, whole, occurrence)?;
            check_overlap_closure(
                &*self.graph,
                vertex,
                composition.occurrences().iter().copied(),
            )?;
            composition
        };
        #[cfg(debug_assertions)]
        let label = composed_label(
            &*self.graph,
            expected.occurrences().iter().copied(),
        );

        self.mutate();
        let dropped = {
            let mut handle = self.vertex_mut(vertex);
            #[cfg(debug_assertions)]
            handle.set_label(label);
            handle.extend_composition(occurrence)
        };
        #[cfg(any(debug_assertions, feature = "test-api"))]
        debug_assert!(
            self.graph
                .vertex(vertex)
                .and_then(|v| v.node().composite())
                .is_some_and(|c| c.occurrences().eq(
                    expected.occurrences().iter().copied()
                )),
            "in-place extension differs from the union path"
        );
        self.relink(vertex, dropped, vec![occurrence]);
        Ok(Token::new(vertex, TokenWidth(occurrence.end().0)))
    }
}
