//! Guard of the one connection path (daemon plan §5.9): front ends obtain
//! their backend through `context_api::connect`. A front end's source under
//! `tools/*/src` that constructs a `Session`, a `RemoteBackend` or a socket
//! client itself fails this test, so routing, hints and the socket checks
//! cannot be bypassed. Test modules (`#[cfg(test)]` to the end of a file)
//! are not front-end code.

use std::path::{
    Path,
    PathBuf,
};

/// Constructions that only `connect` (or the daemon) may make.
const FORBIDDEN: [&str; 7] = [
    "Session::new(",
    "Session::with_",
    "RemoteBackend::new(",
    "RemoteBackend::unix",
    "UnixStream::connect(",
    "EventStream::connect",
    "Agent::with_parts(",
];

/// `(file, construction, why)` that may stay.
const ALLOWED: [(&str, &str, &str); 2] = [
    (
        "http/context-http/src/admin.rs",
        "UnixStream::connect(",
        "the daemon crate's own client: `serve` attaching to the daemon of its store",
    ),
    (
        "mcp/context-mcp/src/lib.rs",
        "Session::new(",
        "the in-process MCP server until it connects through `connect` (task D5)",
    ),
];

fn sources(
    dir: &Path,
    out: &mut Vec<PathBuf>,
) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// The source without its test module.
fn front_end_code(text: &str) -> &str {
    let end = ["\n#[cfg(test)]", "\n#[cfg(all(test"]
        .iter()
        .filter_map(|marker| text.find(marker))
        .min()
        .unwrap_or(text.len());
    &text[..end]
}

#[test]
fn front_ends_connect_only_through_connect() {
    let tools = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    let mut files = Vec::new();
    for tool in std::fs::read_dir(&tools).unwrap() {
        let tool = tool.unwrap().path();
        if !tool.is_dir() {
            continue;
        }
        for krate in std::fs::read_dir(&tool).unwrap() {
            let src = krate.unwrap().path().join("src");
            if src.is_dir() {
                sources(&src, &mut files);
            }
        }
    }
    assert!(
        files.iter().any(|file| file.ends_with("cli/context-cli/src/main.rs")),
        "the scan finds the front ends: {files:?}"
    );
    let mut found = Vec::new();
    let mut used = Vec::new();
    for file in &files {
        let text = std::fs::read_to_string(file).unwrap();
        let relative = file.strip_prefix(&tools).unwrap().to_string_lossy().into_owned();
        for pattern in FORBIDDEN {
            if !front_end_code(&text).contains(pattern) {
                continue;
            }
            match ALLOWED.iter().find(|(path, allowed, _)| relative == *path && pattern == *allowed) {
                Some(allowed) => used.push(*allowed),
                None => found.push(format!("{relative}: {pattern}")),
            }
        }
    }
    assert!(
        found.is_empty(),
        "front ends must obtain backends through context_api::connect: {found:#?}"
    );
    for allowed in ALLOWED {
        assert!(used.contains(&allowed), "stale exception, remove it: {allowed:?}");
    }
}
