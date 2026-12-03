//! Guard of the one connection path (daemon plan §5.9): front ends obtain
//! their backend through `context_api::connect`. A front end's source under
//! `tools/*/src` that constructs a `Session`, a `RemoteBackend` or a socket
//! client itself fails this test, so routing, hints and the socket checks
//! cannot be bypassed. Test modules (`#[cfg(test)] mod tests`) are not
//! front-end code; other `#[cfg(test)]` items do not hide what follows.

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

/// The source without its test modules: a `#[cfg(test)]` (or
/// `#[cfg(all(test, …))]`) attribute followed by `mod tests { … }` or
/// `mod tests;`. Other items under `#[cfg(test)]` (a type alias, a test
/// hook) are not test modules, so the code after them is scanned.
fn front_end_code(text: &str) -> String {
    let mut code = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        let Some(start) = ["#[cfg(test)]", "#[cfg(all(test"].iter().filter_map(|marker| rest.find(marker)).min()
        else {
            code.push_str(rest);
            return code;
        };
        let attribute_end = start + rest[start..].find(']').map_or(rest.len() - start, |end| end + 1);
        let item = rest[attribute_end..].trim_start();
        if let Some(after) = item.strip_prefix("mod tests;") {
            code.push_str(&rest[..start]);
            rest = after;
        } else if let Some(body) = item.strip_prefix("mod tests").map(str::trim_start).filter(|body| body.starts_with('{')) {
            code.push_str(&rest[..start]);
            rest = &body[block_len(body)..];
        } else {
            code.push_str(&rest[..attribute_end]);
            rest = &rest[attribute_end..];
        }
    }
}

/// The length of the braced block at the start of `text` (all of `text`
/// if it does not close).
fn block_len(text: &str) -> usize {
    let mut depth = 0usize;
    for (at, c) in text.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return at + 1;
                }
            },
            _ => {},
        }
    }
    text.len()
}

#[test]
fn only_test_modules_are_skipped() {
    let text = "use a::Session;\n\
        #[cfg(test)]\n\
        type Clock = Fake;\n\
        fn open() { Session::new(config) }\n\
        #[cfg(test)]\n\
        mod tests {\n    fn t() { if x { Session::with_y() } }\n}\n\
        #[cfg(all(test, unix))]\n\
        mod tests;\n\
        fn after() { RemoteBackend::new(url) }\n";
    let code = front_end_code(text);
    assert!(code.contains("Session::new(config)"), "{code}");
    assert!(code.contains("type Clock = Fake;"), "{code}");
    assert!(code.contains("RemoteBackend::new(url)"), "{code}");
    assert!(!code.contains("Session::with_y"), "{code}");
    assert!(!code.contains("mod tests"), "{code}");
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
        let code = front_end_code(&text);
        for pattern in FORBIDDEN {
            if !code.contains(pattern) {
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
