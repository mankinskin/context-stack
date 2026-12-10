//! Guards of 01 §8: subscribers are built only in `context-telemetry`, and
//! `tracing` never gets a compile-time level cap.

use std::{
    fs,
    path::{
        Path,
        PathBuf,
    },
};

/// Crates that keep their own subscribers until they are removed.
fn is_legacy(member: &str) -> bool {
    member.ends_with("-legacy") || member.starts_with("tools/context-editor/")
}

/// `path` (relative to the workspace) and a fragment of the line that may
/// use a builder.
const ALLOWED: [(&str, &str); 0] = [];

const BUILDERS: [&str; 7] = [
    "tracing_subscriber::fmt(",
    "tracing_subscriber::registry(",
    "fmt::Subscriber::builder(",
    "Subscriber::builder(",
    "fmt::layer(",
    "set_global_default(",
    "registry()",
];

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_owned()
}

fn members() -> Vec<String> {
    let manifest: toml::Table = fs::read_to_string(root().join("Cargo.toml")).unwrap().parse().unwrap();
    manifest["workspace"]["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|member| member.as_str().unwrap().to_owned())
        .collect()
}

fn rust_files(
    dir: &Path,
    files: &mut Vec<PathBuf>,
) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for path in entries.flatten().map(|entry| entry.path()) {
        if path.is_dir() {
            rust_files(&path, files);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            files.push(path);
        }
    }
}

/// A bare `fmt()` call (not a method such as `x.fmt()`).
fn bare_fmt_call(line: &str) -> bool {
    line.match_indices("fmt()").any(|(at, _)| {
        !line[..at].ends_with(|c: char| c == '.' || c == '_' || c.is_alphanumeric())
    })
}

fn violations(
    relative: &str,
    text: &str,
) -> Vec<String> {
    text.lines()
        .enumerate()
        .filter(|(_, line)| !line.trim_start().starts_with("//"))
        .filter(|(_, line)| BUILDERS.iter().any(|builder| line.contains(builder)) || bare_fmt_call(line))
        .filter(|(_, line)| !ALLOWED.iter().any(|(path, text)| *path == relative && line.contains(text)))
        .map(|(number, line)| format!("{relative}:{}: {}", number + 1, line.trim()))
        .collect()
}

#[test]
fn no_subscriber_builders_outside_context_telemetry() {
    let root = root();
    let mut found = Vec::new();
    let mut scanned = 0;
    for member in members().iter().filter(|member| *member != "context-telemetry" && !is_legacy(member)) {
        let mut files = Vec::new();
        for dir in ["src", "tests"] {
            rust_files(&root.join(member).join(dir), &mut files);
        }
        for file in files {
            let relative = file.strip_prefix(&root).unwrap().to_string_lossy().into_owned();
            found.extend(violations(&relative, &fs::read_to_string(&file).unwrap()));
            scanned += 1;
        }
    }
    assert!(scanned > 100, "the guard found only {scanned} files");
    assert!(found.is_empty(), "build subscribers with context_telemetry::init:\n{}", found.join("\n"));
}

#[test]
fn the_guard_recognizes_builders() {
    let bad = "let a = tracing_subscriber::fmt().init();\nuse x::fmt;\nfmt().init();\nlet _ = tracing_subscriber::registry();";
    assert_eq!(violations("a.rs", bad).len(), 3);
    assert!(violations("a.rs", "// registry()\nself.fmt();\nx.fmt()").is_empty());
}

/// Output macros that library code replaces by tracing events.
const OUTPUT: [&str; 5] = ["println!", "eprintln!", "print!", "eprint!", "dbg!"];

/// Library lines that may print: `path` and a fragment of the line. The
/// panic hook is the last resort: it must work when no subscriber is
/// installed, is filtered, or when the panic comes from inside one, so its
/// two lines (`show_stderr`, `show_backtrace`, both configurable) write to
/// stderr directly after the `tracing::error!` of the same panic.
const PRINT_ALLOWED: [(&str, &str); 2] = [
    ("context-telemetry/src/tracing_utils/panic.rs", "eprintln!(\"\\n🔥 PANIC"),
    ("context-telemetry/src/tracing_utils/panic.rs", "eprintln!(\"Backtrace"),
];

/// Library `src/` files: not a binary (`main.rs`, `bin/`, a crate without
/// `lib.rs`) and not a test module file (`tests/`, `tests.rs`).
fn is_library_file(
    member: &str,
    relative: &str,
    root: &Path,
) -> bool {
    let in_src = relative.strip_prefix(member).and_then(|rest| rest.strip_prefix("/src/"));
    let Some(in_src) = in_src else { return false };
    root.join(member).join("src/lib.rs").exists()
        && in_src != "main.rs"
        && in_src != "tests.rs"
        && !in_src.starts_with("bin/")
        && !in_src.split('/').any(|part| part == "tests")
}

/// The lines of `text` outside `#[cfg(test)] mod name { … }` blocks (found
/// by brace depth; `mod name;` declarations have no body), blanked so line
/// numbers stay.
fn without_test_modules(text: &str) -> Vec<&str> {
    let lines: Vec<&str> = text.lines().collect();
    let mut kept = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let is_test_mod = lines[index].trim() == "#[cfg(test)]"
            && lines.get(index + 1).is_some_and(|next| {
                let next = next.trim_start();
                next.starts_with("mod ") || next.starts_with("pub mod ") || next.starts_with("pub(crate) mod ")
            });
        if !is_test_mod {
            kept.push(lines[index]);
            index += 1;
            continue;
        }
        kept.extend(["", ""]);
        index += 2;
        if lines[index - 1].trim_end().ends_with(';') {
            continue;
        }
        let mut depth: i64 = 0;
        let mut index_in_block = index - 1;
        loop {
            let line = lines[index_in_block];
            depth += line.matches('{').count() as i64 - line.matches('}').count() as i64;
            if index_in_block >= index {
                kept.push("");
            }
            index_in_block += 1;
            if depth <= 0 || index_in_block >= lines.len() {
                break;
            }
        }
        index = index_in_block;
    }
    kept
}

fn print_violations(
    relative: &str,
    text: &str,
) -> Vec<String> {
    without_test_modules(text)
        .into_iter()
        .enumerate()
        .filter(|(_, line)| !line.trim_start().starts_with("//"))
        .filter(|(_, line)| OUTPUT.iter().any(|output| line.contains(output)))
        .filter(|(_, line)| !PRINT_ALLOWED.iter().any(|(path, text)| *path == relative && line.contains(text)))
        .map(|(number, line)| format!("{relative}:{}: {}", number + 1, line.trim()))
        .collect()
}

#[test]
fn no_println_in_library_code() {
    let root = root();
    let mut found = Vec::new();
    let mut scanned = 0;
    for member in members().iter().filter(|member| !is_legacy(member)) {
        let mut files = Vec::new();
        rust_files(&root.join(member).join("src"), &mut files);
        for file in files {
            let relative = file.strip_prefix(&root).unwrap().to_string_lossy().into_owned();
            if is_library_file(member, &relative, &root) {
                found.extend(print_violations(&relative, &fs::read_to_string(&file).unwrap()));
                scanned += 1;
            }
        }
    }
    assert!(scanned > 100, "the guard found only {scanned} library files");
    assert!(found.is_empty(), "use tracing events in library code:\n{}", found.join("\n"));
}

#[test]
fn the_print_guard_recognizes_prints() {
    let text = "fn a() { println!(\"x\"); }\n// eprintln!(\"c\");\n#[cfg(test)]\nmod tests { fn t() { println!(); } }\n";
    assert_eq!(print_violations("a.rs", text).len(), 1);
    let declared = "#[cfg(test)]\nmod tests;\nfn a() { println!(\"x\"); }\n#[cfg(test)]\nmod more {\n    fn t() {\n        println!();\n    }\n}\nfn b() { eprintln!(\"y\"); }\n";
    let found = print_violations("a.rs", declared);
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(found[0].starts_with("a.rs:3:") && found[1].starts_with("a.rs:10:"));
    assert_eq!(print_violations("a.rs", "dbg!(x);\neprint!(\"y\");").len(), 2);
}

#[test]
fn no_max_level_features_of_tracing() {
    let mut manifests = vec![root().join("Cargo.toml")];
    manifests.extend(members().iter().map(|member| root().join(member).join("Cargo.toml")));
    let mut found = Vec::new();
    for manifest in manifests {
        let text = fs::read_to_string(&manifest).unwrap();
        for (number, line) in text.lines().enumerate() {
            if !line.trim_start().starts_with('#') && line.contains("max_level_") {
                found.push(format!("{}:{}: {}", manifest.display(), number + 1, line.trim()));
            }
        }
    }
    assert!(found.is_empty(), "tracing's max_level features hide events from sinks:\n{}", found.join("\n"));
}
