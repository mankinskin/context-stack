//! Creating, reading, searching and rendering.

use super::*;

#[tokio::test]
async fn create_read_search() {
    let (_dir, config) = store();
    let client = connect(config).await;
    let first = ["abcabca", "bcab"];
    let more = ["cabcab\nbca", "xbcay"];

    let (created, err) = call(
        &client,
        "context_create_graph",
        json!({"graph": "demo", "texts": first}),
    )
    .await;
    assert!(!err, "{created}");
    let (read, err) = call(
        &client,
        "context_read",
        json!({"graph": "demo", "texts": more}),
    )
    .await;
    assert!(!err, "{read}");
    let ids: Vec<u64> = input_ids(&created)
        .into_iter()
        .chain(input_ids(&read))
        .collect();
    let texts: Vec<&str> = first.iter().chain(&more).copied().collect();
    assert_eq!(ids.len(), texts.len());

    for query in ["bca", "ab", "c", "abcab", "zz"] {
        let (found, err) = call(
            &client,
            "context_search",
            json!({"graph": "demo", "query": query}),
        )
        .await;
        assert!(!err, "{found}");
        let occurs = texts.iter().any(|text| !brute_force(text, query).is_empty());
        let kind = found["ok"]["search"]["outcome"]["kind"].as_str().unwrap();
        assert_eq!(
            occurs,
            kind == "vertex" || kind == "in_host",
            "query {query:?}: {found}"
        );
    }

    let (summary, err) = call(
        &client,
        "context_search",
        json!({"graph": "demo", "query": "bca"}),
    )
    .await;
    assert!(!err);
    assert!(summary["ok"]["search"]["outcome"]["kind"].is_string());
    let (vertex, err) = call(
        &client,
        "context_vertex",
        json!({"graph": "demo", "vertex": "#0"}),
    )
    .await;
    assert!(!err, "{vertex}");
    assert_eq!(vertex["ok"]["vertex"]["token"]["index"], 0);
    let (missing, err) = call(
        &client,
        "context_search",
        json!({"graph": "nope", "query": "a"}),
    )
    .await;
    assert!(err);
    assert_eq!(missing["error"]["kind"], "not_found");
    assert!(
        missing["error"]["hint"]
            .as_str()
            .unwrap()
            .contains("context_create_graph")
    );
    client.cancel().await.unwrap();
}

/// Deterministic pseudo-random text.
fn noise(
    seed: u64,
    len: usize,
) -> String {
    let mut state = seed;
    (0..len)
        .map(|_| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (b'a' + ((state >> 33) % 6) as u8) as char
        })
        .collect()
}

#[tokio::test]
async fn render_cap() {
    let (_dir, config) = store();
    let client = connect(config).await;
    let texts: Vec<String> = (0..6).map(|seed| noise(seed, 200)).collect();
    let (_, err) = call(
        &client,
        "context_create_graph",
        json!({"graph": "big", "texts": texts}),
    )
    .await;
    assert!(!err);
    let (info, _) =
        call(&client, "context_graph_info", json!({"graph": "big"})).await;
    let vertices = info["ok"]["graph"]["vertex_count"]
        .as_u64()
        .unwrap();
    assert!(vertices > 200, "graph too small for the test: {vertices}");

    let (render, err) =
        call(&client, "context_render", json!({"graph": "big"})).await;
    assert!(err, "{render}");
    assert_eq!(render["error"]["kind"], "too_large");
    assert!(render["error"]["hint"].as_str().unwrap().contains("root"));

    // A small subgraph renders.
    let (render, err) = call(
        &client,
        "context_render",
        json!({"graph": "big", "root": "#0", "depth": 1}),
    )
    .await;
    assert!(!err, "{render}");
    assert!(render["ok"]["render"]["text"].as_str().is_some());
    client.cancel().await.unwrap();
}
