use context_trace::positioned::PositionedGraphRef;

use super::*;
use context_api::types::LabelWidth;

use crate::store::file::GraphMeta;

pub(crate) fn graph(inputs: &[&str]) -> (PositionedGraph, Vec<VertexIndex>) {
    let graph = PositionedGraphRef::new(PositionedGraph::default());
    let roots = inputs
        .iter()
        .map(|input| context_read::read(&graph, input.chars()).unwrap().index)
        .collect();
    let graph = graph.read().clone();
    (graph, roots)
}

fn gate(
    max_vertices: Option<usize>,
    max_label_chars: Option<usize>,
    force: bool,
) -> Gate {
    Gate {
        max_vertices,
        max_label_chars,
        force,
    }
}

#[test]
fn gate_limits() {
    let ok = |v, l, g: Gate, cap| check_gate(v, l, &g, cap).is_ok();
    assert!(ok(64, 4096, Gate::default(), None));
    assert!(!ok(65, 1, Gate::default(), None));
    assert!(!ok(1, 4097, Gate::default(), None));
    assert!(ok(100, 1, gate(Some(100), None, false), None));
    assert!(!ok(11, 1, gate(Some(10), None, false), None));
    assert!(!ok(1, 11, gate(None, Some(10), false), None));
    assert!(ok(1_000_000, usize::MAX, gate(Some(1), Some(1), true), None));
    assert!(ok(10, 1_000_000, gate(None, None, true), Some(10)));
    assert!(!ok(10, 1, gate(Some(100), None, false), Some(9)));
    assert!(matches!(
        check_gate(11, 5, &gate(None, None, true), Some(10)),
        Err(ApiError::TooLarge { vertices: 11, label_chars: 5, max_vertices: 10, .. })
    ));
}

#[test]
fn escaping() {
    assert_eq!(escape_dot("a\"b\\c\nd"), "a\\\"b\\\\c\\nd");
    assert_eq!(escape_mermaid("a\"[b]#<\n"), "a#quot;#91;b#93;#35;#lt;<br/>");
}

#[test]
fn depth_limited_root_subgraph() {
    let (graph, roots) = graph(&["abcd", "abcdx", "abx"]);
    let root = roots[1];
    let all = subgraph(&graph, Some(root), None);
    let texts = |sub: &Subgraph| -> BTreeSet<String> {
        sub.vertices.iter().map(|&i| text::text(&graph, VertexIndex(i))).collect()
    };
    assert!(texts(&all).iter().all(|t| "abcdx".contains(t.as_str())));
    assert!(texts(&all).contains("a") && texts(&all).contains("abcdx"));
    let zero = subgraph(&graph, Some(root), Some(0));
    assert_eq!(texts(&zero), BTreeSet::from(["abcdx".to_string()]));
    assert!(zero.edges.is_empty());
    let one = subgraph(&graph, Some(root), Some(1));
    let direct: BTreeSet<usize> = children(&graph, root.0).into_iter().map(|(_, c)| c).collect();
    assert_eq!(one.vertices.len(), direct.len() + 1);
    assert!(one.edges.iter().all(|e| one.vertices.contains(&e.child)));
    assert!(one.vertices.len() < all.vertices.len());
}

#[test]
fn ascii_names_leaves_cut_by_depth() {
    let (graph, roots) = graph(&["abcd", "abcdx"]);
    let meta = GraphMeta::new("g");
    let view = View { name: "g", graph: &graph, meta: &meta };
    let limits = Limits::default();
    let root = VertexRef::Index(roots[1].0);
    let run = |depth| {
        render(&view, RenderFormat::Ascii, Some(&root), depth, &Gate::default(), &limits, None)
            .unwrap()
            .text
            .unwrap()
    };
    assert_eq!(
        run(Some(1)),
        "Grammar layout (aligned)\nLeaves (not expanded): abcd, x\n\n(abcdx) -> [abcd, x]\n",
    );
    let full = run(None);
    assert!(full.contains("Atoms: a, b, c, d, x\n"), "{full}");
    assert!(!full.contains("Leaves (not expanded)"), "{full}");
}

#[test]
fn formats() {
    let (graph, _) = graph(&["a\"b", "a\"bx"]);
    let meta = GraphMeta::new("g");
    let view = View { name: "g", graph: &graph, meta: &meta };
    let limits = Limits::default();
    let run = |format| render(&view, format, None, None, &Gate::default(), &limits, None).unwrap();
    let dot = run(RenderFormat::Dot).text.unwrap();
    assert!(dot.starts_with("digraph \"g\" {"), "{dot}");
    assert!(dot.contains("[label=\"a\\\"b\"]"), "{dot}");
    assert!(dot.contains("shape=box"), "{dot}");
    let mermaid = run(RenderFormat::Mermaid).text.unwrap();
    assert!(mermaid.starts_with("graph TD\n"));
    assert!(mermaid.contains("[\"a#quot;b\"]"), "{mermaid}");
    assert!(mermaid.contains("-->|0|"), "{mermaid}");
    let json = run(RenderFormat::Json);
    assert!(json.text.is_none());
    assert_eq!(json.graph.unwrap().vertices.len(), json.vertices);

    let truncated = Limits { label_width: Some(LabelWidth::Chars(2)), ..Limits::default() };
    let dot = render(&view, RenderFormat::Dot, None, None, &Gate::default(), &truncated, None)
        .unwrap()
        .text
        .unwrap();
    assert!(dot.contains("a\\\"…"), "{dot}");
    let ascii = render(&view, RenderFormat::Ascii, None, None, &Gate::default(), &truncated, None)
        .unwrap()
        .text
        .unwrap();
    assert!(ascii.contains('#'), "colliding truncated labels are disambiguated: {ascii}");

    let atom = render(&view, RenderFormat::Json, Some(&VertexRef::Text("x".into())), None, &Gate::default(), &limits, None);
    assert_eq!(atom.unwrap().graph.unwrap().vertices[0].label, "x");

    let (empty, _) = self::graph(&[]);
    let view = View { name: "e", graph: &empty, meta: &meta };
    let ascii = render(&view, RenderFormat::Ascii, None, None, &Gate::default(), &limits, None);
    assert_eq!(ascii.unwrap().text.unwrap(), "(empty graph)");
}
