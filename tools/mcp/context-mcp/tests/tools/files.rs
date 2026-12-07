//! File reads and `allow_fs`.

use super::*;

#[tokio::test]
async fn files_require_allow_fs() {
    let (dir, config) = store();
    let docs = dir.path().join("docs");
    fs::create_dir_all(&docs).unwrap();
    fs::write(docs.join("a.txt"), "hello world").unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("b.txt"), "secret").unwrap();

    let client = connect(config.clone()).await;
    let (refused, err) = call(
        &client,
        "context_read",
        json!({"graph": "g", "files": [docs.join("a.txt")], "create": true}),
    )
    .await;
    assert!(err);
    assert_eq!(refused["error"]["kind"], "forbidden");
    client.cancel().await.unwrap();

    let client = connect(McpConfig {
        allow_fs: Some(docs.clone()),
        ..config
    })
    .await;
    let (read, err) = call(
        &client,
        "context_read",
        json!({"graph": "g", "files": ["a.txt"], "create": true}),
    )
    .await;
    assert!(!err, "{read}");
    assert_eq!(read["ok"]["read"]["inputs"][0]["chars"], 11);
    let (refused, err) = call(
        &client,
        "context_read",
        json!({"graph": "g", "files": [outside.path().join("b.txt")]}),
    )
    .await;
    assert!(err);
    assert_eq!(refused["error"]["kind"], "forbidden");
    client.cancel().await.unwrap();
}
