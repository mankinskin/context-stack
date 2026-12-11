use context_api::{
    error::ApiError,
    types::{
        ExportFormat,
        Gate,
        ImportData,
        InputRecord,
    },
};
use context_render::{
    GraphView,
    testing::graph,
    text,
};
use context_trace::positioned::PositionedGraph;

use crate::{
    export::export,
    import::import,
    native::{
        self,
        GraphMeta,
    },
};

fn meta(
    graph: &PositionedGraph,
    roots: &[context_trace::VertexIndex],
) -> GraphMeta {
    let mut meta = GraphMeta::new("g");
    for (i, &root) in roots.iter().enumerate() {
        meta.inputs.push(InputRecord {
            id: i as u32,
            label: format!("in{i}"),
            token: root.0,
            width: text::width(graph, root),
            read_at: native::now(),
            vertex: None,
        });
    }
    meta
}

fn texts(
    graph: &PositionedGraph,
    meta: &GraphMeta,
) -> Vec<String> {
    meta.inputs
        .iter()
        .map(|i| text::text(graph, context_trace::VertexIndex(i.token)))
        .collect()
}

#[test]
fn round_trips() {
    let (graph, roots) = graph(&["abcab", "bca", "a", "abcab"]);
    let meta = meta(&graph, &roots);
    let view = GraphView { name: "g", graph: &graph, inputs: &meta.inputs };
    let force = Gate { force: true, ..Gate::default() };

    let v3 = export(&view, &meta, ExportFormat::InterchangeV3, &force, None).unwrap();
    assert_eq!(v3.bytes, v3.data.len() as u64);
    let (imported_meta, imported) =
        import("h", ImportData::InterchangeV3 { document: v3.data }).unwrap();
    assert_eq!(imported.to_interchange(), graph.to_interchange());
    assert_eq!(imported_meta.name, "h");
    assert_eq!(imported_meta.inputs[1].label, "corpus[1]");
    assert_eq!(texts(&imported, &imported_meta), ["abcab", "bca", "a", "abcab"]);

    let native = export(&view, &meta, ExportFormat::Native, &Gate::default(), Some(0)).unwrap();
    let (native_meta, native_graph) =
        import("n", ImportData::Native { base64: native.data }).unwrap();
    assert_eq!(native_graph.to_interchange(), graph.to_interchange());
    assert_eq!(native_meta.name, "n");
    assert_eq!(native_meta.inputs, meta.inputs);
}

#[test]
fn interchange_export_is_gated_and_import_validates() {
    let (graph, roots) = graph(&["abcab"]);
    let meta = meta(&graph, &roots);
    let view = GraphView { name: "g", graph: &graph, inputs: &meta.inputs };
    let tiny = Gate { max_vertices: Some(1), ..Gate::default() };
    assert!(matches!(
        export(&view, &meta, ExportFormat::InterchangeV3, &tiny, None),
        Err(ApiError::TooLarge { .. })
    ));
    let invalid = |data| matches!(import("x", data), Err(ApiError::InvalidInput(_)));
    assert!(invalid(ImportData::InterchangeV3 { document: "{".into() }));
    assert!(invalid(ImportData::InterchangeV3 {
        document: r#"{"format_version":3,"corpus":["ab"],"vertices":{"a":[],"b":[]}}"#.into()
    }));
    assert!(invalid(ImportData::Native { base64: "!!".into() }));
}
