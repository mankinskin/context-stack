use crate::{
    Lookup,
    lookup,
};

use super::util::{
    fixture,
    span,
};

#[test]
fn outcomes() {
    let graph = fixture("repeat_abcabc").graph;

    assert_eq!(
        lookup(&graph, "").unwrap(),
        Lookup::NotFound {
            unknown: Vec::new(),
        }
    );
    assert_eq!(
        lookup(&graph, "zaxz").unwrap(),
        Lookup::NotFound {
            unknown: vec!['z', 'x'],
        }
    );
    assert_eq!(
        lookup(&graph, "z").unwrap(),
        Lookup::NotFound {
            unknown: vec!['z'],
        }
    );
    assert!(matches!(
        lookup(&graph, "abcabc").unwrap(),
        Lookup::Vertex {
            response: Some(_),
            ..
        }
    ));
    assert!(matches!(
        lookup(&graph, "a").unwrap(),
        Lookup::Vertex {
            response: None,
            ..
        }
    ));
    let Lookup::Contained { response } = lookup(&graph, "abca").unwrap() else {
        panic!("abca should be contained");
    };
    assert_eq!(response.span(), span(0, 4));
    let Lookup::Contained { response } = lookup(&graph, "bcab").unwrap() else {
        panic!("bcab should be contained");
    };
    assert_eq!(response.span(), span(1, 5));
    let Lookup::Partial { response, matched } = lookup(&graph, "cabb").unwrap() else {
        panic!("cabb should be partial");
    };
    assert_eq!(response.span(), span(2, 5));
    assert_eq!(matched, 3);
}
