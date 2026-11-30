//! Model-only rules on compositions: `maximal`, `Composition::crossing`,
//! and `validate` on every fixture and on a corrupted graph.

use pretty_assertions::assert_eq;

use super::model::named;
use crate::{
    Token,
    graph::vertex::VertexIndex,
    positioned::{
        Composition,
        CompositionError,
        Occurrence,
        PositionedError,
        VertexNode,
        fixtures::fixture_graphs,
        maximal,
        maximal_delta,
    },
};

fn occ(
    offset: usize,
    token: Token,
) -> Occurrence {
    Occurrence::new(offset, token)
}

#[cfg(any(debug_assertions, feature = "test-api"))]
#[test]
fn validate_rejects_an_overlap_that_is_not_a_vertex() {
    let (mut graph, names) = named(&[
        ("abc", &[(0, "a"), (1, "b"), (2, "c")]),
        ("bcd", &[(0, "b"), (1, "c"), (2, "d")]),
        ("abcd", &[(0, "abc"), (3, "d")]),
    ]);
    let [abc, bcd, abcd, d] = ["abc", "bcd", "abcd", "d"].map(|name| names[name]);
    // Corrupt `abcd` into `[abc@0, bcd@1]`: content agrees, but `bc` is no vertex.
    let composition = Composition::new(vec![occ(0, abc), occ(1, bcd)]).unwrap();
    graph.vertices[abcd.index.0].node = VertexNode::Composite(composition);
    graph.vertices[d.index.0].parents.remove(&abcd.index);
    graph.vertices[bcd.index.0]
        .parents
        .insert(abcd.index, [1.into()].into());
    assert_eq!(
        graph.validate(),
        Err(PositionedError::OverlapNotVertex {
            owner: abcd.index,
            left: occ(0, abc),
            right: occ(1, bcd),
        })
    );
}

#[test]
fn maximal_drops_duplicates_and_contained_occurrences() {
    let a = Token::new(VertexIndex(0), 1);
    let ab = Token::new(VertexIndex(1), 2);
    let abc = Token::new(VertexIndex(2), 3);
    let bc = Token::new(VertexIndex(3), 2);
    assert_eq!(
        maximal(vec![
            occ(1, bc),
            occ(0, a),
            occ(0, abc),
            occ(1, bc),
            occ(0, ab),
            occ(2, a)
        ]),
        [occ(0, abc)]
    );
    assert_eq!(
        maximal(vec![
            occ(2, bc),
            occ(1, bc),
            occ(0, ab),
            occ(1, a),
            occ(1, bc)
        ]),
        [occ(0, ab), occ(1, bc), occ(2, bc)],
        "partial overlaps are kept"
    );
    assert_eq!(maximal(Vec::<Occurrence>::new()), []);
}

/// `maximal_delta` of `old` and `added` agrees with the rebuild
/// `maximal(old ∪ added)`; returns `(range, removed, inserted)` or the error.
fn delta(
    old: &[Occurrence],
    added: &[Occurrence],
) -> Result<(std::ops::Range<usize>, Vec<Occurrence>, Vec<Occurrence>), CompositionError> {
    let mut composition = Composition::new(old.to_vec()).unwrap();
    let rebuilt = Composition::new(maximal([old, added].concat()));
    let delta = match maximal_delta(&composition, added) {
        Ok(delta) => delta,
        Err(error) => {
            assert_eq!(Err(error.clone()), rebuilt, "same error as the rebuild");
            return Err(error);
        },
    };
    composition.splice(&delta);
    assert_eq!(Ok(composition), rebuilt, "same result as the rebuild");
    let range = delta.range();
    let (removed, inserted) = delta.into_changes();
    Ok((range, removed, inserted))
}

#[test]
fn maximal_delta_changes_only_the_window_of_the_kept_additions() {
    let t = |index: usize, width: usize| Token::new(VertexIndex(index), width);
    let [a, b, c, d] = [0, 1, 2, 3].map(|i| occ(i, t(i, 1)));
    let abcd = [a, b, c, d];
    let bc = occ(1, t(10, 2));
    assert_eq!(
        delta(&abcd, &[bc]),
        Ok((1..3, vec![b, c], vec![bc])),
        "contained neighbours are removed"
    );
    let (ab, cd) = (occ(0, t(11, 2)), occ(2, t(12, 2)));
    assert_eq!(
        delta(&[ab, cd], &[occ(1, t(1, 1))]),
        Ok((0..0, vec![], vec![])),
        "an addition contained in an existing occurrence is dropped"
    );
    assert_eq!(
        delta(&abcd, &[occ(1, t(20, 1))]),
        Ok((0..0, vec![], vec![])),
        "an exact tie keeps the existing occurrence"
    );
    let abc = occ(0, t(13, 3));
    assert_eq!(
        delta(&abcd, &[bc, abc, occ(1, t(21, 2))]),
        Ok((0..3, vec![a, b, c], vec![abc])),
        "additions contained in later ones cancel"
    );
    let bcd = occ(1, t(14, 3));
    assert_eq!(delta(&abcd, &[abc]), Ok((0..3, vec![a, b, c], vec![abc])), "first");
    assert_eq!(delta(&abcd, &[bcd]), Ok((1..4, vec![b, c, d], vec![bcd])), "last");
    assert_eq!(
        delta(&abcd, &[abc, bcd]),
        Ok((0..4, vec![a, b, c, d], vec![abc, bcd])),
        "overlapping additions share removed occurrences"
    );
    assert_eq!(
        delta(&[ab, cd], &[bc]),
        Ok((1..1, vec![], vec![bc])),
        "a crossing addition is inserted between its neighbours"
    );
    assert_eq!(
        delta(&abcd, &[occ(0, t(15, 4))]),
        Err(CompositionError::TooFew),
        "a whole-width addition"
    );
    assert_eq!(
        delta(&abcd, &[occ(5, t(16, 1))]),
        Err(CompositionError::Gap(4.into())),
        "an addition past the end leaves a gap"
    );
}

#[test]
fn crossing_equals_the_brute_force_filter_on_every_fixture_composition() {
    for fixture in fixture_graphs() {
        for vertex in fixture.graph.vertices.iter() {
            let Some(composition) = vertex.composition() else {
                continue;
            };
            for p in 0..=vertex.width().0 + 1 {
                let expected: Vec<Occurrence> = composition
                    .occurrences()
                    .iter()
                    .filter(|o| o.offset.0 < p && p < o.end().0)
                    .copied()
                    .collect();
                assert_eq!(
                    composition.crossing(p),
                    expected.as_slice(),
                    "{}: {vertex} at {p}",
                    fixture.name
                );
            }
        }
    }
}

#[test]
fn validate_passes_on_every_fixture() {
    for fixture in fixture_graphs() {
        fixture
            .graph
            .validate()
            .unwrap_or_else(|error| panic!("{}: {error}", fixture.name));
    }
}
