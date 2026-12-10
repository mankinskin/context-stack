//! Guard of the thin daemon (plan 04 §3): the daemon maps the protocol to the
//! algorithm crates; it does not loop over sequences, encode graphs or carry
//! progress callbacks through its signatures.

use std::{
    fs,
    path::{
        Path,
        PathBuf,
    },
};

const ROOT: &str = env!("CARGO_MANIFEST_DIR");

/// Names of the removed daemon-side algorithms and codecs.
const BANNED: [&str; 9] = [
    "read_observed",
    "read_traced",
    "read_steps",
    "find_ancestor",
    "insert_match",
    "split_each",
    "to_interchange",
    "from_interchange",
    "ascii_dag",
];

/// Progress plumbing that graph code no longer takes as a parameter.
const NO_CALLBACKS: [&str; 3] = ["EventSink", "SignalSink", "Observer"];

fn sources(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(sources(&path));
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
    out.sort();
    out
}

fn src() -> Vec<(PathBuf, String)> {
    sources(&Path::new(ROOT).join("src"))
        .into_iter()
        .map(|path| {
            let text = fs::read_to_string(&path).unwrap();
            (path, text)
        })
        .collect()
}

/// Occurrences of `needle` not preceded by an identifier character.
fn count_words(
    text: &str,
    needle: &str,
) -> usize {
    text.match_indices(needle)
        .filter(|(at, _)| {
            !text[..*at]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '_')
        })
        .count()
}

#[test]
fn removed_algorithms_and_codecs_stay_out_of_the_daemon() {
    let hits: Vec<_> = src()
        .iter()
        .flat_map(|(path, text)| {
            BANNED
                .iter()
                .filter(|name| text.contains(**name))
                .map(move |name| format!("{}: {name}", path.display()))
        })
        .collect();
    assert!(hits.is_empty(), "banned identifiers in src/: {hits:#?}");
    let manifest = fs::read_to_string(Path::new(ROOT).join("Cargo.toml")).unwrap();
    assert!(!manifest.contains("ascii_dag"), "Cargo.toml depends on ascii_dag");
}

#[test]
fn the_only_reader_call_is_the_read_mapping() {
    let calls: Vec<_> = src()
        .iter()
        .map(|(path, text)| (path.clone(), count_words(text, "Reader::")))
        .filter(|(_, count)| *count > 0)
        .collect();
    let total: usize = calls.iter().map(|(_, count)| count).sum();
    assert_eq!(total, 1, "`Reader::` in src/: {calls:#?}");
    assert!(calls[0].0.ends_with("ops/read.rs"), "{calls:#?}");
}

#[test]
fn graph_code_takes_no_progress_callbacks() {
    let graphs = Path::new(ROOT).join("src/graphs");
    let hits: Vec<_> = ["exec.rs", "run.rs", "read.rs"]
        .iter()
        .flat_map(|file| {
            let text = fs::read_to_string(graphs.join(file)).unwrap();
            NO_CALLBACKS
                .iter()
                .filter(|name| text.contains(**name))
                .map(|name| format!("graphs/{file}: {name}"))
                .collect::<Vec<_>>()
        })
        .collect();
    assert!(hits.is_empty(), "progress callbacks in graphs/: {hits:#?}");
}

#[test]
fn event_sink_is_owned_by_delivery() {
    let delivery = Path::new(ROOT).join("src/host/delivery");
    let tests = Path::new(ROOT).join("src/host/tests");
    let hits: Vec<_> = src().into_iter()
        .filter(|(path, text)| {
            !path.starts_with(&delivery) && !path.starts_with(&tests) && text.contains("EventSink")
        })
        .map(|(path, _)| path)
        .collect();
    assert!(hits.is_empty(), "EventSink used outside delivery: {hits:#?}");
}
