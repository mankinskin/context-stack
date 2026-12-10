//! Guard of the one connection path (daemon plan §5.9): front ends obtain
//! their backend through `context_api::connect`. A front end's source under
//! `tools/*/src` that constructs a `Graphs`, a `RemoteBackend` or a socket
//! client itself fails this test, so routing, hints and the socket checks
//! cannot be bypassed. Test modules (`#[cfg(test)] mod tests`, inline or
//! as a `tests.rs` file or `tests/` directory) are not front-end code; other
//! `#[cfg(test)]` items do not hide what follows.

use std::path::{
    Path,
    PathBuf,
};

/// Constructions that only `connect` (or the daemon) may make.
const FORBIDDEN: [&str; 7] = [
    "Graphs::new(",
    "Graphs::with_",
    "RemoteBackend::new(",
    "RemoteBackend::unix",
    "UnixStream::connect(",
    "EventStream::connect",
    "Agent::with_parts(",
];

/// `(file, construction, why)` that may stay.
const ALLOWED: [(&str, &str, &str); 1] = [(
    "http/context-http/src/admin.rs",
    "UnixStream::connect(",
    "the daemon crate's own client: `serve` attaching to the daemon of its store",
)];

fn sources(
    dir: &Path,
    out: &mut Vec<PathBuf>,
) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if is_test_module(&path) {
            continue;
        }
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// A `tests.rs` file or `tests/` directory that every parent module
/// declaring it declares as a test module (`#[cfg(test)] mod tests;`, see
/// [`front_end_code`]); a crate with both `lib.rs` and `main.rs` may declare
/// it twice.
fn is_test_module(path: &Path) -> bool {
    let is_tests = match path.file_name().and_then(|name| name.to_str()) {
        Some("tests.rs") => path.is_file(),
        Some("tests") => path.is_dir(),
        _ => false,
    };
    let Some(dir) = path.parent().filter(|_| is_tests) else {
        return false;
    };
    let mut parents = vec![
        dir.join("mod.rs"),
        dir.join("lib.rs"),
        dir.join("main.rs"),
    ];
    if let (Some(up), Some(name)) = (dir.parent(), dir.file_name()) {
        parents.push(up.join(name).with_extension("rs"));
    }
    let texts: Vec<String> = parents
        .iter()
        .filter_map(|parent| std::fs::read_to_string(parent).ok())
        .collect();
    texts.iter().any(|text| text.contains("mod tests;"))
        && texts.iter().all(|text| !front_end_code(text).contains("mod tests;"))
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
    let text = "use a::Graphs;\n\
        #[cfg(test)]\n\
        type Clock = Fake;\n\
        fn open() { Graphs::new(config) }\n\
        #[cfg(test)]\n\
        mod tests {\n    fn t() { if x { Graphs::with_y() } }\n}\n\
        #[cfg(all(test, unix))]\n\
        mod tests;\n\
        fn after() { RemoteBackend::new(url) }\n";
    let code = front_end_code(text);
    assert!(code.contains("Graphs::new(config)"), "{code}");
    assert!(code.contains("type Clock = Fake;"), "{code}");
    assert!(code.contains("RemoteBackend::new(url)"), "{code}");
    assert!(!code.contains("Graphs::with_y"), "{code}");
    assert!(!code.contains("mod tests"), "{code}");
}

#[test]
fn test_module_files_are_skipped_only_when_declared_as_tests() {
    let src = tempfile::tempdir().unwrap();
    let server = src.path().join("server");
    let client = src.path().join("client");
    let both = src.path().join("both");
    for (dir, declaration) in [
        (&server, "#[cfg(test)]\nmod tests;\n"),
        (&client, "mod tests;\n"),
        (&both, "#[cfg(test)]\nmod tests;\n"),
    ] {
        std::fs::create_dir(dir).unwrap();
        std::fs::write(dir.join("mod.rs"), declaration).unwrap();
        std::fs::write(dir.join("tests.rs"), "fn t() { Graphs::new(c) }\n").unwrap();
    }
    std::fs::write(both.join("main.rs"), "mod tests;\n").unwrap();
    let mut files = Vec::new();
    sources(src.path(), &mut files);
    assert!(!files.contains(&server.join("tests.rs")), "{files:?}");
    assert!(files.contains(&client.join("tests.rs")), "{files:?}");
    assert!(files.contains(&both.join("tests.rs")), "{files:?}");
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

/// There is no in-process route (redesign D3): no file of the connection
/// path, its tests included, names a `Graphs` or `GraphsConfig`.
#[test]
fn the_connection_path_has_no_session() {
    fn files(
        dir: &Path,
        out: &mut Vec<PathBuf>,
    ) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                out.push(path);
            }
        }
    }
    let connect = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../context-api/src/daemon/connect");
    let mut found = Vec::new();
    files(&connect, &mut found);
    assert!(found.iter().any(|file| file.ends_with("connect/mod.rs")), "{found:?}");
    let named: Vec<&PathBuf> = found
        .iter()
        .filter(|file| std::fs::read_to_string(file).unwrap().contains("Graphs"))
        .collect();
    assert!(named.is_empty(), "the connection path names a Graphs: {named:#?}");
}

/// Files of `crate` (`cli` or `mcp`) under `tools/<crate>/context-<crate>/src`
/// outside test modules, relative to `tools/`.
fn client_sources(tools: &Path) -> Vec<(String, String)> {
    let mut files = Vec::new();
    for client in ["cli/context-cli", "mcp/context-mcp"] {
        sources(&tools.join(client).join("src"), &mut files);
    }
    files
        .iter()
        .map(|file| {
            let relative = file.strip_prefix(tools).unwrap().to_string_lossy().into_owned();
            (relative, front_end_code(&std::fs::read_to_string(file).unwrap()))
        })
        .collect()
}

/// Only the daemon opens graphs (redesign D1): the clients' code uses no
/// path of `context_daemon` or `context_http` (their test modules may, as
/// dev-dependencies), they do not depend on `context-daemon`, the CLI is a
/// pure client (D2: no `context-http`, no `context-mcp`), and `context-api`
/// does not depend on the graph crates, `context-render` and
/// `context-format`, and `context-render` does not depend on
/// `context-format`.
#[test]
fn clients_and_the_api_do_not_reach_the_graphs() {
    let tools = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    let files = client_sources(&tools);
    assert!(
        files.iter().any(|(file, _)| file == "mcp/context-mcp/src/lib.rs"),
        "the scan finds both clients: {:?}",
        files.iter().map(|(file, _)| file).collect::<Vec<_>>()
    );
    let mut found = Vec::new();
    for (file, code) in &files {
        // A path, not the name: the MCP tool `context_daemon` is no link.
        for name in ["context_daemon::", "context_http::"] {
            if code.contains(name) {
                found.push(format!("{file}: {name}"));
            }
        }
    }
    assert!(found.is_empty(), "clients must not link the daemon: {found:#?}");
    // The resolved manifests (every table form and target), not the text.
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
        assert!(!deps.iter().any(|dep| dep == "context-daemon"), "{client} depends on context-daemon: {deps:?}");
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

/// Every `.rs` file under `dir`, test modules included.
fn all_sources(
    dir: &Path,
    out: &mut Vec<PathBuf>,
) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            all_sources(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// One duration text for every client (redesign D17): in the `src/` of
/// `context-api`, `context-daemon`, `context-cli`, `context-mcp` and
/// `context-http`, only `display::duration_text` turns a `Duration` or a
/// millisecond count into a `String`, and the replaced formatters do not
/// come back.
#[test]
fn durations_have_one_text() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..").canonicalize().unwrap();
    let mut files = Vec::new();
    for krate in [
        "context-api",
        "context-daemon",
        "tools/cli/context-cli",
        "tools/mcp/context-mcp",
        "tools/http/context-http",
    ] {
        all_sources(&root.join(krate).join("src"), &mut files);
    }
    let removed = [
        ("", "fn round_eta"),
        ("", "fn approx("),
        ("", "fn eta_text"),
        ("tools/cli/context-cli/src/progress/line.rs", "fn elapsed("),
        ("tools/cli/context-cli/src/daemon/status.rs", "fn duration("),
    ];
    let mut found = Vec::new();
    for file in &files {
        let relative = file.strip_prefix(&root).unwrap().to_string_lossy().into_owned();
        let text = std::fs::read_to_string(file).unwrap();
        for (path, name) in removed {
            if relative.starts_with(path) && text.contains(name) {
                found.push(format!("{relative}: {name}"));
            }
        }
        // Signatures from `fn` to their body: a `Duration` or `…ms: u64`
        // parameter and a `String` result.
        for (start, _) in text.match_indices("fn ") {
            let signature = &text[start..];
            let signature = &signature[..signature.find(['{', ';']).unwrap_or(signature.len())];
            let (params, result) = signature.split_once("->").unwrap_or((signature, ""));
            if result.trim() == "String"
                && (params.contains("Duration") || params.contains("ms: u64"))
                && !signature.starts_with("fn duration_text(")
            {
                found.push(format!("{relative}: {}", signature.split('(').next().unwrap()));
            }
        }
    }
    assert!(
        files.iter().any(|file| file.ends_with("display/time.rs")),
        "the scan finds the formatter: {files:?}"
    );
    assert!(found.is_empty(), "format durations with context_api::display::duration_text: {found:#?}");
}
