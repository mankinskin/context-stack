//! Reader scaling harness (reader scaling plan S0 & chunking benchmark B1):
//! time contiguous reads, chunked reads (`compare`), or fixed-probe reads into
//! pre-read graphs (`graph`, `probe`).
//!
//! ```sh
//! cargo run --release -p context-read --features scaling --bin read_scaling -- \
//!     /tmp/corpus.txt input 32000 --dump /tmp/32k.json --trace /tmp/32k.csv
//! cargo run --release -p context-read --features scaling --bin read_scaling -- \
//!     /tmp/corpus.txt graph 128000
//! cargo run --release -p context-read --features scaling --bin read_scaling -- \
//!     /tmp/corpus.txt compare 32000 --chunks 1000,4000,16000 --runs 3
//! cargo run --release -p context-read --features scaling --bin read_scaling -- \
//!     /tmp/corpus.txt probe 32000 --chunk 2000 --probe-size 2000 --runs 3
//! ```

use std::{
    collections::BTreeMap,
    fs,
    io::{
        BufWriter,
        Write,
    },
    path::{
        Path,
        PathBuf,
    },
    sync::{
        Arc,
        Mutex,
    },
    time::Instant,
};

use context_read::{
    ReadStep,
    Reader,
    StepKind,
};
use context_telemetry::{
    Interest,
    Signal,
    attach,
    from_fn,
};
use context_trace::positioned::PositionedGraphRef;

const USAGE: &str = "\
read_scaling <corpus> input <n> [--dump <file>] [--trace <file>]
read_scaling <corpus> graph <n>
read_scaling <corpus> compare <n> [--chunks <c1,c2,...>] [--runs <k>] [--steps] [--no-read-set] [--csv <path>]
read_scaling <corpus> probe <n> [--chunk <c>] [--probe-size <p>] [--prefixes <p1,p2,...>] [--runs <k>] [--csv <path>]";

const GRAPH_CHUNK: usize = 2000;
const DEFAULT_CHUNKS: &[usize] = &[1000, 4000, 16000, 64000];
const DEFAULT_COMPARE_CSV: &str = "target/bench-results/read_scaling_compare.csv";
const DEFAULT_PROBE_CSV: &str = "target/bench-results/read_scaling_probe.csv";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [corpus_path, mode, n, options @ ..] = args.as_slice() else {
        panic!("{}", USAGE);
    };
    let raw = fs::read_to_string(corpus_path).expect("reading the corpus");
    let corpus: Vec<char> = raw.chars().collect();
    let n: usize = n.parse().expect(USAGE);
    assert!(n <= corpus.len(), "the corpus has only {} chars", corpus.len());
    let option = |name: &str| {
        options
            .iter()
            .position(|option| option == name)
            .map(|i| options.get(i + 1).expect(USAGE).clone())
    };
    let flag = |name: &str| options.iter().any(|option| option == name);

    match mode.as_str() {
        "input" => input(&corpus[..n], option("--dump"), option("--trace")),
        "graph" => graph(&corpus, n),
        "compare" => {
            let chunks = match option("--chunks") {
                Some(spec) => parse_usize_list(&spec),
                None => default_chunk_sizes(n),
            };
            let runs: usize = option("--runs")
                .map(|v| v.parse().expect(USAGE))
                .unwrap_or(3);
            assert!(runs > 0, "--runs must be >= 1");
            let csv_path = PathBuf::from(
                option("--csv").unwrap_or_else(|| DEFAULT_COMPARE_CSV.to_string()),
            );
            let corpus_id = corpus_label(corpus_path);
            let text: String = corpus[..n].iter().collect();
            compare(
                &corpus_id,
                &text,
                n,
                &chunks,
                runs,
                flag("--steps"),
                !flag("--no-read-set"),
                &csv_path,
            );
        },
        "probe" => {
            let chunk_size: usize = option("--chunk")
                .map(|v| v.parse().expect(USAGE))
                .unwrap_or(GRAPH_CHUNK);
            let probe_size: usize = option("--probe-size")
                .map(|v| v.parse().expect(USAGE))
                .unwrap_or(GRAPH_CHUNK);
            let prefixes = match option("--prefixes") {
                Some(spec) => parse_usize_list(&spec),
                None => default_prefixes(n),
            };
            let runs: usize = option("--runs")
                .map(|v| v.parse().expect(USAGE))
                .unwrap_or(3);
            assert!(runs > 0, "--runs must be >= 1");
            let csv_path = PathBuf::from(
                option("--csv").unwrap_or_else(|| DEFAULT_PROBE_CSV.to_string()),
            );
            let corpus_id = corpus_label(corpus_path);
            probe(&corpus_id, &corpus, &prefixes, chunk_size, probe_size, runs, &csv_path);
        },
        _ => panic!("{}", USAGE),
    }
}

/// Partition `text` into consecutive chunks of at most `chunk_chars` Unicode
/// scalar values. Concatenating the returned chunks reproduces `text` exactly.
fn partition_chars(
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

fn parse_usize_list(spec: &str) -> Vec<usize> {
    let list: Vec<usize> = spec
        .split(',')
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().parse::<usize>().expect(USAGE))
        .collect();
    assert!(!list.is_empty(), "empty numeric list");
    list
}

fn default_chunk_sizes(n: usize) -> Vec<usize> {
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

fn default_prefixes(n: usize) -> Vec<usize> {
    let mut out = vec![0, n / 4, n / 2, (3 * n) / 4, n];
    out.sort_unstable();
    out.dedup();
    out
}

fn corpus_label(path: &str) -> String {
    Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(path)
        .to_string()
}

fn sibling_csv(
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

fn create_csv(path: &Path) -> BufWriter<fs::File> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).expect("creating CSV parent directory");
        }
    }
    BufWriter::new(fs::File::create(path).expect("creating CSV file"))
}

fn median(values: &[f64]) -> f64 {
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

#[derive(Default, Clone, Copy)]
struct StepTotals {
    steps: usize,
    expansions: usize,
    forward: usize,
}

fn run_with_optional_steps<R>(
    collect_steps: bool,
    f: impl FnOnce() -> R,
) -> (R, Option<StepTotals>) {
    if !collect_steps {
        return (f(), None);
    }
    context_telemetry::test::init();
    let totals = Arc::new(Mutex::new(StepTotals::default()));
    let sink = {
        let totals = totals.clone();
        from_fn(move |record| {
            let Some(step) = ReadStep::decode(record) else {
                return;
            };
            let mut totals = totals.lock().unwrap();
            totals.steps += 1;
            match step.kind {
                StepKind::Expansion { .. } => totals.expansions += 1,
                StepKind::Forward(width) => totals.forward += width,
                StepKind::Unknown => {},
            }
        })
    };
    let span = tracing::info_span!("scaling_compare");
    attach(&span, Interest::signal::<ReadStep>(), Arc::new(sink)).expect("sink layer");
    let out = span.in_scope(f);
    let totals = *totals.lock().unwrap();
    (out, Some(totals))
}

struct CompareRow {
    trial: usize,
    case: &'static str,
    chunk_size: usize,
    chunk_count: usize,
    elapsed_ms: f64,
    chars_per_sec: f64,
    vertices: usize,
    steps: Option<StepTotals>,
}

struct ChunkRow {
    trial: usize,
    chunk_size: usize,
    chunk_index: usize,
    chunk_chars: usize,
    elapsed_ms: f64,
    chars_per_sec: f64,
    vertices_after: usize,
}

#[allow(clippy::too_many_arguments)]
fn compare(
    corpus_id: &str,
    text: &str,
    total_chars: usize,
    chunk_sizes: &[usize],
    runs: usize,
    collect_steps: bool,
    include_read_set: bool,
    csv_path: &Path,
) {
    let partitions: Vec<(usize, Vec<String>)> = chunk_sizes
        .iter()
        .map(|&chunk_size| {
            let chunks = partition_chars(text, chunk_size);
            let joined: String = chunks.concat();
            assert_eq!(
                joined, text,
                "partition of chunk_size={chunk_size} did not reconstruct corpus"
            );
            (chunk_size, chunks)
        })
        .collect();

    let mut rows = Vec::new();
    let mut chunk_rows = Vec::new();

    for trial in 1..=runs {
        // R1: one contiguous Reader::read of the full corpus.
        {
            let graph = PositionedGraphRef::default();
            let start = Instant::now();
            let (_, steps) = run_with_optional_steps(collect_steps, || {
                let token = Reader::new(&graph).read(text);
                assert_eq!(token.map(|t| t.width.0).unwrap_or(0), total_chars);
            });
            let elapsed_s = start.elapsed().as_secs_f64();
            let vertices = graph.read().vertex_count();
            rows.push(CompareRow {
                trial,
                case: "R1_contiguous",
                chunk_size: total_chars,
                chunk_count: 1,
                elapsed_ms: elapsed_s * 1e3,
                chars_per_sec: total_chars as f64 / elapsed_s.max(1e-9),
                vertices,
                steps,
            });
        }

        // R2: sequential Reader::read calls for each chunk on the same graph.
        for (chunk_size, chunks) in &partitions {
            let graph = PositionedGraphRef::default();
            let mut per_chunk = Vec::with_capacity(chunks.len());
            let start = Instant::now();
            let (_, steps) = run_with_optional_steps(collect_steps, || {
                let reader = Reader::new(&graph);
                let mut seen_chars = 0usize;
                for (chunk_index, chunk) in chunks.iter().enumerate() {
                    let c_start = Instant::now();
                    let token = reader.read(chunk);
                    let c_elapsed_s = c_start.elapsed().as_secs_f64();
                    let c_chars = token.map(|t| t.width.0).unwrap_or(0);
                    seen_chars += c_chars;
                    let vertices_after = graph.read().vertex_count();
                    per_chunk.push(ChunkRow {
                        trial,
                        chunk_size: *chunk_size,
                        chunk_index,
                        chunk_chars: c_chars,
                        elapsed_ms: c_elapsed_s * 1e3,
                        chars_per_sec: c_chars as f64 / c_elapsed_s.max(1e-9),
                        vertices_after,
                    });
                }
                assert_eq!(seen_chars, total_chars);
            });
            let elapsed_s = start.elapsed().as_secs_f64();
            let vertices = graph.read().vertex_count();
            rows.push(CompareRow {
                trial,
                case: "R2_seq_chunks",
                chunk_size: *chunk_size,
                chunk_count: chunks.len(),
                elapsed_ms: elapsed_s * 1e3,
                chars_per_sec: total_chars as f64 / elapsed_s.max(1e-9),
                vertices,
                steps,
            });
            chunk_rows.extend(per_chunk);
        }

        // R3 (diagnostic): one Reader::read_set with all chunks.
        if include_read_set {
            for (chunk_size, chunks) in &partitions {
                let graph = PositionedGraphRef::default();
                let start = Instant::now();
                let (_, steps) = run_with_optional_steps(collect_steps, || {
                    let tokens = Reader::new(&graph).read_set(chunks);
                    let seen_chars: usize = tokens
                        .into_iter()
                        .map(|t| t.map(|tok| tok.width.0).unwrap_or(0))
                        .sum();
                    assert_eq!(seen_chars, total_chars);
                });
                let elapsed_s = start.elapsed().as_secs_f64();
                let vertices = graph.read().vertex_count();
                rows.push(CompareRow {
                    trial,
                    case: "R3_read_set_diag",
                    chunk_size: *chunk_size,
                    chunk_count: chunks.len(),
                    elapsed_ms: elapsed_s * 1e3,
                    chars_per_sec: total_chars as f64 / elapsed_s.max(1e-9),
                    vertices,
                    steps,
                });
            }
        }
    }

    // Write aggregate CSV.
    let mut csv = create_csv(csv_path);
    writeln!(
        csv,
        "corpus,total_chars,trial,case,chunk_size,chunk_count,elapsed_ms,chars_per_sec,vertices,steps,expansions,forward_chars,instrumented"
    )
    .unwrap();
    for r in &rows {
        let (steps, expansions, forward) = match r.steps {
            Some(s) => (s.steps.to_string(), s.expansions.to_string(), s.forward.to_string()),
            None => (String::new(), String::new(), String::new()),
        };
        writeln!(
            csv,
            "{},{},{},{},{},{},{:.3},{:.1},{},{},{},{},{}",
            corpus_id,
            total_chars,
            r.trial,
            r.case,
            r.chunk_size,
            r.chunk_count,
            r.elapsed_ms,
            r.chars_per_sec,
            r.vertices,
            steps,
            expansions,
            forward,
            collect_steps
        )
        .unwrap();
    }
    csv.flush().unwrap();

    // Write per-chunk CSV for R2.
    let chunk_csv_path = sibling_csv(csv_path, "chunks");
    let mut chunk_csv = create_csv(&chunk_csv_path);
    writeln!(
        chunk_csv,
        "corpus,total_chars,trial,case,chunk_size,chunk_index,chunk_chars,elapsed_ms,chars_per_sec,vertices_after"
    )
    .unwrap();
    for c in &chunk_rows {
        writeln!(
            chunk_csv,
            "{},{},{},R2_seq_chunks,{},{},{},{:.3},{:.1},{}",
            corpus_id,
            total_chars,
            c.trial,
            c.chunk_size,
            c.chunk_index,
            c.chunk_chars,
            c.elapsed_ms,
            c.chars_per_sec,
            c.vertices_after
        )
        .unwrap();
    }
    chunk_csv.flush().unwrap();

    // Print concise summary table grouped by (case, chunk_size).
    let mut groups: BTreeMap<(&'static str, usize, usize), Vec<&CompareRow>> = BTreeMap::new();
    for r in &rows {
        groups
            .entry((r.case, r.chunk_size, r.chunk_count))
            .or_default()
            .push(r);
    }

    println!(
        "corpus={} total_chars={} runs={} instrumented={}",
        corpus_id, total_chars, runs, collect_steps
    );
    if collect_steps {
        println!(
            "{:<18} {:>10} {:>6} {:>11} {:>21} {:>11} {:>9} {:>9} {:>9} {:>10}",
            "case",
            "chunk_size",
            "chunks",
            "median_ms",
            "min..max_ms",
            "chars/s",
            "vertices",
            "steps",
            "expans",
            "fwd_chars"
        );
    } else {
        println!(
            "{:<18} {:>10} {:>6} {:>11} {:>21} {:>11} {:>9}",
            "case", "chunk_size", "chunks", "median_ms", "min..max_ms", "chars/s", "vertices"
        );
    }
    for ((case, chunk_size, chunk_count), group) in groups {
        let times: Vec<f64> = group.iter().map(|r| r.elapsed_ms).collect();
        let med_ms = median(&times);
        let min_ms = times.iter().copied().fold(f64::INFINITY, f64::min);
        let max_ms = times.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let med_cps = total_chars as f64 / (med_ms / 1e3).max(1e-9);
        let vertices = group.last().unwrap().vertices;
        if collect_steps {
            let s = group.last().unwrap().steps.unwrap_or_default();
            println!(
                "{:<18} {:>10} {:>6} {:>11.2} {:>9.2}..{:<10.2} {:>11.0} {:>9} {:>9} {:>9} {:>10}",
                case,
                chunk_size,
                chunk_count,
                med_ms,
                min_ms,
                max_ms,
                med_cps,
                vertices,
                s.steps,
                s.expansions,
                s.forward
            );
        } else {
            println!(
                "{:<18} {:>10} {:>6} {:>11.2} {:>9.2}..{:<10.2} {:>11.0} {:>9}",
                case, chunk_size, chunk_count, med_ms, min_ms, max_ms, med_cps, vertices
            );
        }
    }
    println!(
        "csv: {} (chunks: {})",
        csv_path.display(),
        chunk_csv_path.display()
    );
}

/// R4: build prefix of each length in chunks of `chunk_size`, then time one
/// fixed probe of `probe_size` chars from after the largest prefix.
fn probe(
    corpus_id: &str,
    corpus: &[char],
    prefixes: &[usize],
    chunk_size: usize,
    probe_size: usize,
    runs: usize,
    csv_path: &Path,
) {
    let max_prefix = prefixes.iter().copied().max().unwrap_or(0);
    assert!(
        max_prefix + probe_size <= corpus.len(),
        "corpus has {} chars, need at least max_prefix({}) + probe_size({})",
        corpus.len(),
        max_prefix,
        probe_size
    );
    let probe_text: String = corpus[max_prefix..max_prefix + probe_size].iter().collect();

    let mut csv = create_csv(csv_path);
    writeln!(
        csv,
        "corpus,trial,prefix_chars,chunk_size,probe_chars,vertices_before,vertices_after,probe_ms,chars_per_sec"
    )
    .unwrap();

    let mut by_prefix: BTreeMap<usize, Vec<(f64, usize, usize)>> = BTreeMap::new();
    for trial in 1..=runs {
        for &prefix_chars in prefixes {
            let prefix_text: String = corpus[..prefix_chars].iter().collect();
            let prefix_chunks = partition_chars(&prefix_text, chunk_size);
            let graph = PositionedGraphRef::default();
            let reader = Reader::new(&graph);
            for chunk in &prefix_chunks {
                reader.read(chunk);
            }
            let vertices_before = graph.read().vertex_count();
            let start = Instant::now();
            let token = reader.read(&probe_text);
            let elapsed_s = start.elapsed().as_secs_f64();
            assert_eq!(token.map(|t| t.width.0).unwrap_or(0), probe_size);
            let vertices_after = graph.read().vertex_count();
            let probe_ms = elapsed_s * 1e3;
            let cps = probe_size as f64 / elapsed_s.max(1e-9);
            writeln!(
                csv,
                "{},{},{},{},{},{},{},{:.3},{:.1}",
                corpus_id,
                trial,
                prefix_chars,
                chunk_size,
                probe_size,
                vertices_before,
                vertices_after,
                probe_ms,
                cps
            )
            .unwrap();
            by_prefix
                .entry(prefix_chars)
                .or_default()
                .push((probe_ms, vertices_before, vertices_after));
        }
    }
    csv.flush().unwrap();

    println!(
        "R4 probe: corpus={} chunk_size={} probe_chars={} runs={}",
        corpus_id, chunk_size, probe_size, runs
    );
    println!(
        "{:>12} {:>10} {:>10} {:>11} {:>21} {:>11}",
        "prefix_chars", "v_before", "v_after", "median_ms", "min..max_ms", "chars/s"
    );
    for (prefix_chars, entries) in by_prefix {
        let times: Vec<f64> = entries.iter().map(|e| e.0).collect();
        let med_ms = median(&times);
        let min_ms = times.iter().copied().fold(f64::INFINITY, f64::min);
        let max_ms = times.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let cps = probe_size as f64 / (med_ms / 1e3).max(1e-9);
        let (_, vb, va) = entries.last().unwrap();
        println!(
            "{:>12} {:>10} {:>10} {:>11.2} {:>9.2}..{:<10.2} {:>11.0}",
            prefix_chars, vb, va, med_ms, min_ms, max_ms, cps
        );
    }
    println!("csv: {}", csv_path.display());
}

/// One read of `input` into an empty graph.
fn input(
    input: &[char],
    dump: Option<String>,
    trace: Option<String>,
) {
    let graph = PositionedGraphRef::default();
    let trace = Arc::new(Mutex::new(trace.map(|path| {
        let mut file = std::io::BufWriter::new(std::fs::File::create(path).expect("trace file"));
        writeln!(file, "elapsed_ms,chars").unwrap();
        file
    })));
    let start = Instant::now();
    #[derive(Default)]
    struct Totals {
        steps: usize,
        expansions: usize,
        forward: usize,
        next: usize,
    }
    let totals = Arc::new(Mutex::new(Totals {
        next: 1000,
        ..Totals::default()
    }));
    let sink = {
        let totals = totals.clone();
        let trace = trace.clone();
        let window = Mutex::new(Instant::now());
        from_fn(move |record| {
            let Some(step) = ReadStep::decode(record) else {
                return;
            };
            let mut totals = totals.lock().unwrap();
            totals.steps += 1;
            match step.kind {
                StepKind::Expansion { .. } => totals.expansions += 1,
                StepKind::Forward(width) => totals.forward += width,
                StepKind::Unknown => {},
            }
            if let Some(file) = trace.lock().unwrap().as_mut() {
                writeln!(file, "{:.3},{}", start.elapsed().as_secs_f64() * 1e3, step.root).unwrap();
            }
            while step.root >= totals.next {
                let mut window = window.lock().unwrap();
                println!(
                    "pos {:>6}  window {:>8.1} ms  total {:>7.2} s  steps {}",
                    totals.next,
                    window.elapsed().as_secs_f64() * 1e3,
                    start.elapsed().as_secs_f64(),
                    totals.steps
                );
                *window = Instant::now();
                totals.next += 1000;
            }
        })
    };
    // Until `context-telemetry` provides a profile `init`.
    context_telemetry::test::init();
    let span = tracing::info_span!("scaling");
    attach(&span, Interest::signal::<ReadStep>(), Arc::new(sink)).expect("sink layer");
    let input: String = input.iter().collect();
    span.in_scope(|| Reader::new(&graph).read(&input));
    if let Some(file) = trace.lock().unwrap().as_mut() {
        file.flush().unwrap();
    }
    let totals = totals.lock().unwrap();
    println!(
        "n {} total {:.2} s steps {} expansions {} forward-chars {} vertices {}",
        input.chars().count(),
        start.elapsed().as_secs_f64(),
        totals.steps,
        totals.expansions,
        totals.forward,
        graph.read().vertex_count()
    );
    if let Some(path) = dump {
        let data = graph.read().to_interchange();
        std::fs::write(path, serde_json::to_vec(&data).unwrap()).expect("dump file");
    }
}

/// Read the first `n` chars as inputs of [`GRAPH_CHUNK`] chars, then time
/// one fresh read of the last [`GRAPH_CHUNK`] chars of the corpus.
fn graph(
    corpus: &[char],
    n: usize,
) {
    let graph = PositionedGraphRef::default();
    for chunk in corpus[..n].chunks(GRAPH_CHUNK) {
        context_read::read(&graph, chunk.iter().copied());
    }
    let vertices = graph.read().vertex_count();
    let probe = &corpus[corpus.len() - GRAPH_CHUNK..];
    let start = Instant::now();
    context_read::read(&graph, probe.iter().copied());
    println!(
        "graph-chars {:>6} vertices {:>6}  probe {:>7.2} s",
        n,
        vertices,
        start.elapsed().as_secs_f64()
    );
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

        let single = partition_chars(text, 6);
        assert_eq!(single, vec![text]);

        let larger = partition_chars(text, 100);
        assert_eq!(larger, vec![text]);

        assert!(partition_chars("", 4).is_empty());
    }

    #[test]
    fn median_handles_odd_and_even_counts() {
        assert_eq!(median(&[30.0, 10.0, 20.0]), 20.0);
        assert_eq!(median(&[40.0, 10.0, 20.0, 30.0]), 25.0);
    }
}
