//! Shared corpus loading, Unicode partitioning, stats, CSV, and fixture helpers.

use std::{
    fs,
    io::BufWriter,
    path::{
        Path,
        PathBuf,
    },
};

use clap::Args;
use serde::Deserialize;

pub const DEFAULT_CHARS: usize = 16_000;
pub const DEFAULT_CHUNKS: &[usize] = &[1000, 4000, 16000, 64000];

/// Shared corpus and trial options flattened into corpus-based benchmark commands.
#[derive(Debug, Clone, Args)]
pub struct CorpusArgs {
    /// Path to a UTF-8 corpus file; omit to use the built-in deterministic corpus.
    #[arg(long)]
    pub corpus: Option<PathBuf>,

    /// Number of Unicode characters to read from the start of the corpus.
    #[arg(long, default_value_t = DEFAULT_CHARS)]
    pub chars: usize,

    /// Comma-separated chunk sizes in Unicode characters (defaults to 1000,4000,16000,64000 < chars).
    #[arg(long, value_delimiter = ',')]
    pub chunks: Option<Vec<usize>>,

    /// Number of interleaved trials per case.
    #[arg(long, default_value_t = 3, value_parser = parse_positive_usize)]
    pub runs: usize,

    /// Output CSV path (defaults under target/bench-results/).
    #[arg(long)]
    pub csv: Option<PathBuf>,
}

pub fn parse_positive_usize(raw: &str) -> Result<usize, String> {
    let value: usize = raw.parse().map_err(|e| format!("invalid integer `{raw}`: {e}"))?;
    if value == 0 {
        return Err("value must be >= 1".to_string());
    }
    Ok(value)
}

/// Workspace root derived from `CARGO_MANIFEST_DIR` (`tools/context-bench`).
pub fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Resolve an input path relative to cwd first, falling back to the workspace root.
pub fn resolve_input_path(path: &Path) -> PathBuf {
    if path.is_absolute() || path.exists() {
        path.to_path_buf()
    } else {
        let candidate = workspace_root().join(path);
        if candidate.exists() {
            candidate
        } else {
            path.to_path_buf()
        }
    }
}

/// Resolve an output path relative to the workspace root when not absolute.
pub fn resolve_output_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        workspace_root().join(path)
    }
}

/// Default directory for benchmark CSV outputs (`<target>/bench-results`).
pub fn results_dir() -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace_root().join("target"))
        .join("bench-results")
}

/// Deterministic natural-looking repetitive corpus used when `--corpus` is omitted.
pub fn builtin_corpus(target_chars: usize) -> String {
    const PARAGRAPHS: &[&str] = &[
        "The context graph learns frequent sequence patterns as it reads text and reuses them to recognize recurring substrings quickly. ",
        "Splitting a large document into sequential requests introduces chunk boundaries that remove cross-boundary overlaps while preserving per-chunk structure. ",
        "Request execution in the daemon separates graph mutation from persistence so deferred saves can isolate algorithm and request overhead from disk writes. ",
        "Measuring both contiguous and chunked reads on the exact same ordered corpus reveals how chunk size, graph growth, and save policy affect throughput. ",
    ];
    let mut out = String::new();
    let mut i = 0usize;
    while out.chars().count() < target_chars {
        out.push_str(PARAGRAPHS[i % PARAGRAPHS.len()]);
        if i % 7 == 6 {
            out.push('\n');
        }
        i += 1;
    }
    out.chars().take(target_chars).collect()
}

/// Loaded corpus slice ready for benchmarking.
pub struct LoadedCorpus {
    pub label: String,
    pub text: String,
    pub chars: usize,
}

/// Load `count` Unicode characters from `path` (or the built-in corpus if `None`).
pub fn load_corpus(
    path: Option<&Path>,
    count: usize,
) -> LoadedCorpus {
    match path {
        Some(path) => {
            let resolved = resolve_input_path(path);
            let raw = fs::read_to_string(&resolved)
                .unwrap_or_else(|e| panic!("reading corpus `{}`: {e}", resolved.display()));
            let chars: Vec<char> = raw.chars().collect();
            assert!(
                count <= chars.len(),
                "corpus `{}` has only {} chars, requested {}",
                resolved.display(),
                chars.len(),
                count
            );
            let text: String = chars[..count].iter().collect();
            let label = resolved
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("corpus")
                .to_string();
            LoadedCorpus {
                label,
                text,
                chars: count,
            }
        },
        None => {
            let text = builtin_corpus(count);
            let chars = text.chars().count();
            LoadedCorpus {
                label: "builtin".to_string(),
                text,
                chars,
            }
        },
    }
}

/// Load all characters of a corpus file (or a built-in corpus of `min_chars`).
pub fn load_full_corpus(
    path: Option<&Path>,
    min_chars: usize,
) -> (String, Vec<char>) {
    match path {
        Some(path) => {
            let resolved = resolve_input_path(path);
            let raw = fs::read_to_string(&resolved)
                .unwrap_or_else(|e| panic!("reading corpus `{}`: {e}", resolved.display()));
            let chars: Vec<char> = raw.chars().collect();
            let label = resolved
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("corpus")
                .to_string();
            (label, chars)
        },
        None => ("builtin".to_string(), builtin_corpus(min_chars).chars().collect()),
    }
}

/// Partition `text` into consecutive chunks of at most `chunk_chars` Unicode
/// scalar values. Concatenating the returned chunks reproduces `text` exactly.
pub fn partition_chars(
    text: &str,
    chunk_chars: usize,
) -> Vec<String> {
    assert!(chunk_chars > 0, "chunk_chars must be > 0");
    if text.is_empty() {
        return Vec::new();
    }
    let mut chunks = Vec::new();
    let mut start = 0;
    let mut count = 0;
    for (byte_idx, _) in text.char_indices() {
        if count == chunk_chars {
            chunks.push(text[start..byte_idx].to_string());
            start = byte_idx;
            count = 0;
        }
        count += 1;
    }
    if start < text.len() {
        chunks.push(text[start..].to_string());
    }
    chunks
}

pub fn default_chunk_sizes(n: usize) -> Vec<usize> {
    let sizes: Vec<usize> = DEFAULT_CHUNKS.iter().copied().filter(|&c| c < n).collect();
    if !sizes.is_empty() {
        return sizes;
    }
    let mut fallback = Vec::new();
    for div in [4usize, 2] {
        let c = (n / div).max(1);
        if c < n && !fallback.contains(&c) {
            fallback.push(c);
        }
    }
    if fallback.is_empty() {
        fallback.push(n.max(1));
    }
    fallback
}

pub fn verified_partitions(
    text: &str,
    chunk_sizes: &[usize],
) -> Vec<(usize, Vec<String>)> {
    chunk_sizes
        .iter()
        .map(|&chunk_size| {
            let chunks = partition_chars(text, chunk_size);
            assert_eq!(
                chunks.concat(),
                text,
                "partition of chunk_size={chunk_size} did not reconstruct corpus"
            );
            (chunk_size, chunks)
        })
        .collect()
}

pub fn median(values: &[f64]) -> f64 {
    assert!(!values.is_empty());
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        sorted[mid]
    } else {
        (sorted[mid - 1] + sorted[mid]) / 2.0
    }
}

pub fn spread(values: &[f64]) -> (f64, f64, f64) {
    let med = median(values);
    let min = values.iter().copied().fold(f64::INFINITY, f64::min);
    let max = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    (med, min, max)
}

pub fn sibling_csv(
    csv_path: &Path,
    suffix: &str,
) -> PathBuf {
    let stem = csv_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("results");
    let mut name = format!("{stem}_{suffix}");
    if let Some(ext) = csv_path.extension().and_then(|e| e.to_str()) {
        name.push('.');
        name.push_str(ext);
    }
    csv_path.with_file_name(name)
}

pub fn create_csv(path: &Path) -> BufWriter<fs::File> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).expect("creating CSV parent directory");
        }
    }
    BufWriter::new(fs::File::create(path).expect("creating CSV file"))
}

/// Fixture scenario entry from `crates/context-read/tests/fixtures/v3/scenarios.json`
/// (loaded directly without `context-trace/test-api`).
#[derive(Clone, Debug, Deserialize)]
pub struct FixtureScenario {
    pub name: String,
    pub inputs: Vec<String>,
}

pub fn load_fixture_scenarios() -> Vec<FixtureScenario> {
    let path = workspace_root().join("crates/context-read/tests/fixtures/v3/scenarios.json");
    let bytes = fs::read(&path)
        .unwrap_or_else(|e| panic!("reading fixture manifest `{}`: {e}", path.display()));
    let scenarios: Vec<FixtureScenario> = serde_json::from_slice(&bytes)
        .unwrap_or_else(|e| panic!("parsing fixture manifest `{}`: {e}", path.display()));
    assert!(!scenarios.is_empty(), "empty fixture manifest");
    scenarios
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partition_preserves_unicode_and_handles_short_tail() {
        let text = "äöü€😀日本語abc";
        assert_eq!(text.chars().count(), 11);

        let chunks = partition_chars(text, 3);
        assert_eq!(chunks, vec!["äöü", "€😀日", "本語a", "bc"]);
        assert_eq!(chunks.concat(), text);
        assert_eq!(chunks.last().unwrap().chars().count(), 2);
    }

    #[test]
    fn partition_exact_multiple_single_chunk_and_empty() {
        let text = "αβγδεζ";
        let exact = partition_chars(text, 2);
        assert_eq!(exact, vec!["αβ", "γδ", "εζ"]);
        assert_eq!(exact.concat(), text);

        assert_eq!(partition_chars(text, 6), vec![text]);
        assert_eq!(partition_chars(text, 100), vec![text]);
        assert!(partition_chars("", 4).is_empty());
    }

    #[test]
    fn median_and_spread_handle_odd_and_even_counts() {
        assert_eq!(median(&[30.0, 10.0, 20.0]), 20.0);
        assert_eq!(median(&[40.0, 10.0, 20.0, 30.0]), 25.0);
        assert_eq!(spread(&[30.0, 10.0, 20.0]), (20.0, 10.0, 30.0));
    }

    #[test]
    fn fixture_scenarios_load_without_test_api() {
        let scenarios = load_fixture_scenarios();
        assert!(!scenarios.is_empty());
    }
}
