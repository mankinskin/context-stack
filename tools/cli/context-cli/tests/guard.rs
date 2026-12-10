//! Dependency-boundary guard: only the daemon links graph crates; clients
//! (`context-cli`, `context-mcp`) do not depend on `context-daemon` or server
//! crates, `context-api` stays graph-free, and `context-render` does not
//! depend on `context-format`.

use std::path::Path;

#[test]
fn clients_and_the_api_do_not_reach_the_graphs() {
    let tools = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    let metadata = std::process::Command::new(env!("CARGO"))
        .args(["metadata", "--format-version", "1", "--no-deps", "--offline"])
        .current_dir(&tools)
        .output()
        .unwrap();
    assert!(metadata.status.success(), "{}", String::from_utf8_lossy(&metadata.stderr));
    let metadata: serde_json::Value = serde_json::from_slice(&metadata.stdout).unwrap();
    let normal_dependencies = |package: &str| -> Vec<String> {
        let package = metadata["packages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|candidate| candidate["name"] == package)
            .unwrap_or_else(|| panic!("{package} is a workspace member"));
        package["dependencies"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|dependency| dependency["kind"].is_null())
            .map(|dependency| dependency["name"].as_str().unwrap().to_string())
            .collect()
    };
    for client in ["context-cli", "context-mcp"] {
        let deps = normal_dependencies(client);
        assert!(
            !deps.iter().any(|dep| dep == "context-daemon"),
            "{client} depends on context-daemon: {deps:?}"
        );
    }
    let cli = normal_dependencies("context-cli");
    for server in ["context-http", "context-mcp"] {
        assert!(!cli.iter().any(|dep| dep == server), "context-cli depends on {server}: {cli:?}");
    }
    let api = normal_dependencies("context-api");
    for graph in [
        "context-trace",
        "context-search",
        "context-read",
        "context-render",
        "context-format",
    ] {
        assert!(!api.iter().any(|dep| dep == graph), "context-api depends on {graph}: {api:?}");
    }
    let render = normal_dependencies("context-render");
    assert!(
        !render.iter().any(|dep| dep == "context-format"),
        "context-render depends on context-format: {render:?}"
    );
}
