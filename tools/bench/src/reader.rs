//! Reader-only benchmarks: `read input`, `read compare` (R1–R3), `read probe` (R4).

use std::{
    collections::BTreeMap,
    fs,
    io::{
        BufWriter,
        Write,
    },
    path::PathBuf,
    sync::{
        Arc,
        Mutex,
    },
    time::Instant,
};

use clap::{
    Args,
    Subcommand,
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

use crate::common::{
    CorpusArgs,
    create_csv,
    default_chunk_sizes,
    load_corpus,
    load_full_corpus,
    parse_positive_usize,
    partition_chars,
    resolve_output_path,
    results_dir,
    sibling_csv,
    spread,
    verified_partitions,
};

#[derive(Debug, Subcommand)]
pub enum ReadCommand {
    /// Time one contiguous read, optionally dumping the committed graph or per-step trace.
    Input(InputArgs),
    /// Compare contiguous (R1), sequential chunked (R2), and read_set (R3) on the same corpus.
    Compare(CompareArgs),
    /// Build a prefix in chunks and time a fixed probe across growing graph sizes (R4).
    Probe(ProbeArgs),
}

#[derive(Debug, Args)]
pub struct InputArgs {
    /// Path to a UTF-8 corpus file; omit to use the built-in deterministic corpus.
    #[arg(long)]
    pub corpus: Option<PathBuf>,
    /// Number of Unicode characters to read.
    #[arg(long, default_value_t = 32_000)]
    pub chars: usize,
    /// Write the committed graph as content-keyed interchange JSON.
    #[arg(long)]
    pub dump: Option<PathBuf>,
    /// Write per-step `(elapsed_ms, chars)` trace CSV.
    #[arg(long)]
    pub trace: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct CompareArgs {
    #[command(flatten)]
    pub corpus: CorpusArgs,
    /// Collect ReadStep telemetry diagnostics (off by default for uninstrumented primary timing).
    #[arg(long)]
    pub steps: bool,
    /// Skip the diagnostic R3 (Reader::read_set) case.
    #[arg(long)]
    pub no_read_set: bool,
}

#[derive(Debug, Args)]
pub struct ProbeArgs {
    /// Path to a UTF-8 corpus file; omit to use the built-in deterministic corpus.
    #[arg(long)]
    pub corpus: Option<PathBuf>,
    /// Maximum prefix length in Unicode characters (used to derive default `--prefixes`).
    #[arg(long, default_value_t = 64_000)]
    pub chars: usize,
    /// Chunk size used to build the pre-read prefix graph.
    #[arg(long, default_value_t = 2_000, value_parser = parse_positive_usize)]
    pub chunk: usize,
    /// Fixed probe length in Unicode characters (taken immediately after the largest prefix).
    #[arg(long, default_value_t = 2_000, value_parser = parse_positive_usize)]
    pub probe_size: usize,
    /// Comma-separated prefix lengths to evaluate (defaults to 0, n/4, n/2, 3n/4, n).
    #[arg(long, value_delimiter = ',')]
    pub prefixes: Option<Vec<usize>>,
    /// Number of interleaved trials per prefix size.
    #[arg(long, default_value_t = 3, value_parser = parse_positive_usize)]
    pub runs: usize,
    /// Output CSV path (defaults to target/bench-results/read_probe.csv).
    #[arg(long)]
    pub csv: Option<PathBuf>,
}

pub fn run(cmd: ReadCommand) {
    match cmd {
        ReadCommand::Input(args) => run_input(args),
        ReadCommand::Compare(args) => run_compare(args),
        ReadCommand::Probe(args) => run_probe(args),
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
    let span = tracing::info_span!("bench_read_compare");
    attach(&span, Interest::signal::<ReadStep>(), Arc::new(sink)).expect("sink layer");
    let out = span.in_scope(f);
    let totals = *totals.lock().unwrap();
    (out, Some(totals))
}

fn run_input(args: InputArgs) {
    let loaded = load_corpus(args.corpus.as_deref(), args.chars);
    let graph = PositionedGraphRef::default();
    let trace = Arc::new(Mutex::new(args.trace.map(|path| {
        let mut file = BufWriter::new(fs::File::create(path).expect("trace file"));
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
    context_telemetry::test::init();
    let span = tracing::info_span!("bench_read_input");
    attach(&span, Interest::signal::<ReadStep>(), Arc::new(sink)).expect("sink layer");
    span.in_scope(|| Reader::new(&graph).read(&loaded.text));
    if let Some(file) = trace.lock().unwrap().as_mut() {
        file.flush().unwrap();
    }
    let totals = totals.lock().unwrap();
    println!(
        "corpus={} n={} total={:.2}s steps={} expansions={} forward-chars={} vertices={}",
        loaded.label,
        loaded.chars,
        start.elapsed().as_secs_f64(),
        totals.steps,
        totals.expansions,
        totals.forward,
        graph.read().vertex_count()
    );
    if let Some(path) = args.dump {
        let data = graph.read().to_interchange();
        fs::write(path, serde_json::to_vec(&data).unwrap()).expect("dump file");
    }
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

fn run_compare(args: CompareArgs) {
    let loaded = load_corpus(args.corpus.corpus.as_deref(), args.corpus.chars);
    let chunk_sizes = args
        .corpus
        .chunks
        .unwrap_or_else(|| default_chunk_sizes(loaded.chars));
    let partitions = verified_partitions(&loaded.text, &chunk_sizes);
    let csv_path = args
        .corpus
        .csv
        .map(|p| resolve_output_path(&p))
        .unwrap_or_else(|| results_dir().join("read_compare.csv"));

    let mut rows = Vec::new();
    let mut chunk_rows = Vec::new();

    for trial in 1..=args.corpus.runs {
        // R1: one contiguous Reader::read of the full corpus.
        {
            let graph = PositionedGraphRef::default();
            let start = Instant::now();
            let (_, steps) = run_with_optional_steps(args.steps, || {
                let token = Reader::new(&graph).read(&loaded.text);
                assert_eq!(token.map(|t| t.width.0).unwrap_or(0), loaded.chars);
            });
            let elapsed_s = start.elapsed().as_secs_f64();
            rows.push(CompareRow {
                trial,
                case: "R1_contiguous",
                chunk_size: loaded.chars,
                chunk_count: 1,
                elapsed_ms: elapsed_s * 1e3,
                chars_per_sec: loaded.chars as f64 / elapsed_s.max(1e-9),
                vertices: graph.read().vertex_count(),
                steps,
            });
        }

        // R2: sequential Reader::read calls for each chunk on the same graph.
        for (chunk_size, chunks) in &partitions {
            let graph = PositionedGraphRef::default();
            let mut per_chunk = Vec::with_capacity(chunks.len());
            let start = Instant::now();
            let (_, steps) = run_with_optional_steps(args.steps, || {
                let reader = Reader::new(&graph);
                let mut seen_chars = 0usize;
                for (chunk_index, chunk) in chunks.iter().enumerate() {
                    let c_start = Instant::now();
                    let token = reader.read(chunk);
                    let c_elapsed_s = c_start.elapsed().as_secs_f64();
                    let c_chars = token.map(|t| t.width.0).unwrap_or(0);
                    seen_chars += c_chars;
                    per_chunk.push(ChunkRow {
                        trial,
                        chunk_size: *chunk_size,
                        chunk_index,
                        chunk_chars: c_chars,
                        elapsed_ms: c_elapsed_s * 1e3,
                        chars_per_sec: c_chars as f64 / c_elapsed_s.max(1e-9),
                        vertices_after: graph.read().vertex_count(),
                    });
                }
                assert_eq!(seen_chars, loaded.chars);
            });
            let elapsed_s = start.elapsed().as_secs_f64();
            rows.push(CompareRow {
                trial,
                case: "R2_seq_chunks",
                chunk_size: *chunk_size,
                chunk_count: chunks.len(),
                elapsed_ms: elapsed_s * 1e3,
                chars_per_sec: loaded.chars as f64 / elapsed_s.max(1e-9),
                vertices: graph.read().vertex_count(),
                steps,
            });
            chunk_rows.extend(per_chunk);
        }

        // R3 (diagnostic): one Reader::read_set with all chunks.
        if !args.no_read_set {
            for (chunk_size, chunks) in &partitions {
                let graph = PositionedGraphRef::default();
                let start = Instant::now();
                let (_, steps) = run_with_optional_steps(args.steps, || {
                    let tokens = Reader::new(&graph).read_set(chunks);
                    let seen_chars: usize = tokens
                        .into_iter()
                        .map(|t| t.map(|tok| tok.width.0).unwrap_or(0))
                        .sum();
                    assert_eq!(seen_chars, loaded.chars);
                });
                let elapsed_s = start.elapsed().as_secs_f64();
                rows.push(CompareRow {
                    trial,
                    case: "R3_read_set_diag",
                    chunk_size: *chunk_size,
                    chunk_count: chunks.len(),
                    elapsed_ms: elapsed_s * 1e3,
                    chars_per_sec: loaded.chars as f64 / elapsed_s.max(1e-9),
                    vertices: graph.read().vertex_count(),
                    steps,
                });
            }
        }
    }

    let mut csv = create_csv(&csv_path);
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
            loaded.label,
            loaded.chars,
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
            args.steps
        )
        .unwrap();
    }
    csv.flush().unwrap();

    let chunk_csv_path = sibling_csv(&csv_path, "chunks");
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
            loaded.label,
            loaded.chars,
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

    let mut groups: BTreeMap<(&'static str, usize, usize), Vec<&CompareRow>> = BTreeMap::new();
    for r in &rows {
        groups
            .entry((r.case, r.chunk_size, r.chunk_count))
            .or_default()
            .push(r);
    }
    println!(
        "read compare: corpus={} total_chars={} runs={} instrumented={}",
        loaded.label, loaded.chars, args.corpus.runs, args.steps
    );
    if args.steps {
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
        let (med_ms, min_ms, max_ms) = spread(&times);
        let med_cps = loaded.chars as f64 / (med_ms / 1e3).max(1e-9);
        let vertices = group.last().unwrap().vertices;
        if args.steps {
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
    println!("csv: {} (chunks: {})", csv_path.display(), chunk_csv_path.display());
}

fn default_prefixes(n: usize) -> Vec<usize> {
    let mut out = vec![0, n / 4, n / 2, (3 * n) / 4, n];
    out.sort_unstable();
    out.dedup();
    out
}

fn run_probe(args: ProbeArgs) {
    let prefixes = args
        .prefixes
        .unwrap_or_else(|| default_prefixes(args.chars));
    let max_prefix = prefixes.iter().copied().max().unwrap_or(0);
    let (corpus_id, corpus) = load_full_corpus(args.corpus.as_deref(), max_prefix + args.probe_size);
    assert!(
        max_prefix + args.probe_size <= corpus.len(),
        "corpus has {} chars, need at least max_prefix({}) + probe_size({})",
        corpus.len(),
        max_prefix,
        args.probe_size
    );
    let probe_text: String = corpus[max_prefix..max_prefix + args.probe_size]
        .iter()
        .collect();
    let csv_path = args
        .csv
        .map(|p| resolve_output_path(&p))
        .unwrap_or_else(|| results_dir().join("read_probe.csv"));

    let mut csv = create_csv(&csv_path);
    writeln!(
        csv,
        "corpus,trial,prefix_chars,chunk_size,probe_chars,vertices_before,vertices_after,probe_ms,chars_per_sec"
    )
    .unwrap();

    let mut by_prefix: BTreeMap<usize, Vec<(f64, usize, usize)>> = BTreeMap::new();
    for trial in 1..=args.runs {
        for &prefix_chars in &prefixes {
            let prefix_text: String = corpus[..prefix_chars].iter().collect();
            let prefix_chunks = partition_chars(&prefix_text, args.chunk);
            let graph = PositionedGraphRef::default();
            let reader = Reader::new(&graph);
            for chunk in &prefix_chunks {
                reader.read(chunk);
            }
            let vertices_before = graph.read().vertex_count();
            let start = Instant::now();
            let token = reader.read(&probe_text);
            let elapsed_s = start.elapsed().as_secs_f64();
            assert_eq!(token.map(|t| t.width.0).unwrap_or(0), args.probe_size);
            let vertices_after = graph.read().vertex_count();
            let probe_ms = elapsed_s * 1e3;
            let cps = args.probe_size as f64 / elapsed_s.max(1e-9);
            writeln!(
                csv,
                "{},{},{},{},{},{},{},{:.3},{:.1}",
                corpus_id,
                trial,
                prefix_chars,
                args.chunk,
                args.probe_size,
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
        "read probe (R4): corpus={} chunk_size={} probe_chars={} runs={}",
        corpus_id, args.chunk, args.probe_size, args.runs
    );
    println!(
        "{:>12} {:>10} {:>10} {:>11} {:>21} {:>11}",
        "prefix_chars", "v_before", "v_after", "median_ms", "min..max_ms", "chars/s"
    );
    for (prefix_chars, entries) in by_prefix {
        let times: Vec<f64> = entries.iter().map(|e| e.0).collect();
        let (med_ms, min_ms, max_ms) = spread(&times);
        let cps = args.probe_size as f64 / (med_ms / 1e3).max(1e-9);
        let (_, vb, va) = entries.last().unwrap();
        println!(
            "{:>12} {:>10} {:>10} {:>11.2} {:>9.2}..{:<10.2} {:>11.0}",
            prefix_chars, vb, va, med_ms, min_ms, max_ms, cps
        );
    }
    println!("csv: {}", csv_path.display());
}
