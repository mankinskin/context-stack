//! Daemon request-level chunking benchmark (B2): compares reading the same
//! ordered corpus through `Host::execute` as:
//! - `D1_contiguous`: one `Read` request with the full corpus
//! - `D2_seq_chunks`: sequential `Read` requests, one per chunk
//! - `D3_read_set_diag`: one `Read` request containing all chunks (diagnostic;
//!   multi-input read order is unspecified)
//!
//! Primary comparison uses `SavePolicy::Defer` during the timed section and
//! saves once afterwards (`final_save_ms`). A separate production-style run
//! uses `SavePolicy::Auto` (saves after every request).
//!
//! ```sh
//! cargo run --release -p context-daemon --bin read_chunking -- \
//!     --corpus target/bench-results/repo_docs_corpus.txt --chars 32000 --chunks 1000,4000,16000 --runs 3
//! ```
//!
//! Built as a `[[bin]]` rather than a `[[bench]]` so Cargo does not enable
//! `[dev-dependencies]` (`context-trace/test-api`), which turns on per-edit
//! content validation in release builds.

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
        Once,
        atomic::{
            AtomicU64,
            Ordering,
        },
    },
    time::{
        Duration,
        Instant,
    },
};

use context_api::{
    Command,
    CommandResult,
    Request,
    types::{
        Input,
        ReadReport,
        SavePolicy,
        Split,
    },
};
use context_daemon::{
    Caller,
    ExecOptions,
    GraphsConfig,
    Host,
    HostConfig,
};
use context_telemetry::{
    CaptureConfig,
    SinkLayer,
};
use tracing_subscriber::layer::SubscriberExt;

const DEFAULT_CHARS: usize = 16_000;
const DEFAULT_CHUNKS: &[usize] = &[1000, 4000, 16000, 64000];
const DEFAULT_CSV: &str = "target/bench-results/daemon_read_chunking.csv";
const GRAPH_NAME: &str = "bench";

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn resolve_input_path(path: &Path) -> PathBuf {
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

fn resolve_output_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        workspace_root().join(path)
    }
}

const USAGE: &str = "\
read_chunking [--corpus <path>] [--chars <n>] [--chunks <c1,c2,...>] [--runs <k>] \
[--save defer|normal|both] [--no-d3] [--csv <path>]";

static TELEMETRY_INIT: Once = Once::new();

fn init_minimal_telemetry() {
    TELEMETRY_INIT.call_once(|| {
        let subscriber = tracing_subscriber::registry().with(SinkLayer::new());
        let _ = tracing::subscriber::set_global_default(subscriber);
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SaveModeArg {
    Defer,
    Normal,
    Both,
}

struct Config {
    corpus_path: Option<PathBuf>,
    chars: usize,
    chunks: Option<Vec<usize>>,
    runs: usize,
    save: SaveModeArg,
    include_d3: bool,
    csv_path: PathBuf,
}

fn parse_args() -> Config {
    let args: Vec<String> = std::env::args()
        .skip(1)
        .filter(|a| a != "--bench")
        .collect();
    let mut cfg = Config {
        corpus_path: None,
        chars: DEFAULT_CHARS,
        chunks: None,
        runs: 3,
        save: SaveModeArg::Both,
        include_d3: true,
        csv_path: PathBuf::from(DEFAULT_CSV),
    };
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--corpus" => {
                i += 1;
                cfg.corpus_path = Some(PathBuf::from(args.get(i).expect(USAGE)));
            },
            "--chars" => {
                i += 1;
                cfg.chars = args.get(i).expect(USAGE).parse().expect(USAGE);
            },
            "--chunks" => {
                i += 1;
                cfg.chunks = Some(parse_usize_list(args.get(i).expect(USAGE)));
            },
            "--runs" => {
                i += 1;
                cfg.runs = args.get(i).expect(USAGE).parse().expect(USAGE);
                assert!(cfg.runs > 0, "--runs must be >= 1");
            },
            "--save" => {
                i += 1;
                cfg.save = match args.get(i).expect(USAGE).as_str() {
                    "defer" => SaveModeArg::Defer,
                    "normal" => SaveModeArg::Normal,
                    "both" => SaveModeArg::Both,
                    other => panic!("unknown --save value `{other}`\n{USAGE}"),
                };
            },
            "--no-d3" => cfg.include_d3 = false,
            "--csv" => {
                i += 1;
                cfg.csv_path = PathBuf::from(args.get(i).expect(USAGE));
            },
            "--help" | "-h" => {
                println!("{USAGE}");
                std::process::exit(0);
            },
            other => panic!("unexpected argument `{other}`\n{USAGE}"),
        }
        i += 1;
    }
    cfg
}

fn parse_usize_list(spec: &str) -> Vec<usize> {
    let list: Vec<usize> = spec
        .split(',')
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().parse::<usize>().expect(USAGE))
        .collect();
    assert!(!list.is_empty(), "empty --chunks list");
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

/// Deterministic natural-looking repetitive corpus used when `--corpus` is not
/// supplied so `cargo bench -p context-daemon --bench read_chunking` works
/// standalone.
fn builtin_corpus(target_chars: usize) -> String {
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

fn load_corpus(cfg: &Config) -> (String, String, usize) {
    match &cfg.corpus_path {
        Some(path) => {
            let resolved = resolve_input_path(path);
            let raw = fs::read_to_string(&resolved).unwrap_or_else(|e| {
                panic!("reading --corpus file `{}`: {e}", resolved.display())
            });
            let chars: Vec<char> = raw.chars().collect();
            assert!(
                cfg.chars <= chars.len(),
                "corpus has only {} chars, requested {}",
                chars.len(),
                cfg.chars
            );
            let text: String = chars[..cfg.chars].iter().collect();
            let label = resolved
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("corpus")
                .to_string();
            (label, text, cfg.chars)
        },
        None => {
            let text = builtin_corpus(cfg.chars);
            let len = text.chars().count();
            ("builtin".to_string(), text, len)
        },
    }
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

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempStoreDir(PathBuf);

impl TempStoreDir {
    fn new() -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "context-daemon-read-chunking-{}-{seq}",
            std::process::id()
        ));
        if dir.exists() {
            let _ = fs::remove_dir_all(&dir);
        }
        fs::create_dir_all(&dir).expect("creating temp store dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempStoreDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct BenchHost {
    _dir: TempStoreDir,
    host: Host,
}

impl BenchHost {
    fn new_with_empty_graph() -> Self {
        let dir = TempStoreDir::new();
        let mut host_cfg = HostConfig::this_process();
        host_cfg.capture = Some(CaptureConfig::Off);
        host_cfg.events = None;
        host_cfg.trace_events = None;
        // Suppress periodic progress timer emissions during uninstrumented timing.
        host_cfg.timing.progress = Duration::from_secs(3600);
        let host = Host::new(GraphsConfig::new(dir.path()), host_cfg);
        let res = host
            .execute(
                Caller::Anonymous,
                Request::new(Command::New {
                    graph: GRAPH_NAME.into(),
                    overwrite: true,
                }),
                &ExecOptions::default(),
            )
            .into_result();
        assert!(res.is_ok(), "creating empty bench graph failed: {res:?}");
        Self { _dir: dir, host }
    }

    fn exec_read(
        &self,
        request: Request,
    ) -> ReadReport {
        match self
            .host
            .execute(Caller::Anonymous, request, &ExecOptions::default())
            .into_result()
        {
            Ok(CommandResult::Read(report)) => report,
            other => panic!("unexpected read result: {other:?}"),
        }
    }

    fn exec_save(&self) -> f64 {
        let start = Instant::now();
        let res = self
            .host
            .execute(
                Caller::Anonymous,
                Request::new(Command::Save {
                    graph: GRAPH_NAME.into(),
                }),
                &ExecOptions::default(),
            )
            .into_result();
        assert!(res.is_ok(), "final save failed: {res:?}");
        start.elapsed().as_secs_f64() * 1e3
    }
}

fn read_request(
    texts: &[String],
    save: SavePolicy,
) -> Request {
    let inputs = texts
        .iter()
        .map(|text| Input::Text {
            text: text.clone(),
            label: None,
        })
        .collect();
    Request::new(Command::Read {
        graph: GRAPH_NAME.into(),
        inputs,
        split: Split::None,
        create: false,
        save,
        steps: false,
    })
}

struct BenchRow {
    trial: usize,
    case: &'static str,
    save_policy: &'static str,
    chunk_size: usize,
    chunk_count: usize,
    request_count: usize,
    elapsed_ms: f64,
    final_save_ms: f64,
    chars_per_sec: f64,
    vertices: usize,
}

struct ReqRow {
    trial: usize,
    save_policy: &'static str,
    chunk_size: usize,
    req_index: usize,
    req_chars: usize,
    elapsed_ms: f64,
    chars_per_sec: f64,
    vertices_after: usize,
}

fn run_policy(
    text: &str,
    total_chars: usize,
    partitions: &[(usize, Vec<String>)],
    runs: usize,
    include_d3: bool,
    save: SavePolicy,
    save_label: &'static str,
    rows: &mut Vec<BenchRow>,
    req_rows: &mut Vec<ReqRow>,
) {
    let do_final_save = matches!(save, SavePolicy::Defer);

    for trial in 1..=runs {
        // D1: one Read request containing the full corpus.
        {
            let env = BenchHost::new_with_empty_graph();
            let req = read_request(&[text.to_string()], save);
            let start = Instant::now();
            let report = env.exec_read(req);
            let elapsed_s = start.elapsed().as_secs_f64();
            let seen: usize = report.inputs.iter().map(|i| i.chars).sum();
            assert_eq!(seen, total_chars);
            let final_save_ms = if do_final_save { env.exec_save() } else { 0.0 };
            rows.push(BenchRow {
                trial,
                case: "D1_contiguous",
                save_policy: save_label,
                chunk_size: total_chars,
                chunk_count: 1,
                request_count: 1,
                elapsed_ms: elapsed_s * 1e3,
                final_save_ms,
                chars_per_sec: total_chars as f64 / elapsed_s.max(1e-9),
                vertices: report.vertex_count_after,
            });
        }

        // D2: sequential Read requests, one per chunk.
        for (chunk_size, chunks) in partitions {
            let env = BenchHost::new_with_empty_graph();
            let reqs: Vec<Request> = chunks
                .iter()
                .map(|c| read_request(std::slice::from_ref(c), save))
                .collect();
            let mut per_req = Vec::with_capacity(reqs.len());
            let mut seen = 0usize;
            let mut vertices_after = 0usize;

            let start = Instant::now();
            for (req_index, req) in reqs.into_iter().enumerate() {
                let r_start = Instant::now();
                let report = env.exec_read(req);
                let r_elapsed_s = r_start.elapsed().as_secs_f64();
                let r_chars: usize = report.inputs.iter().map(|i| i.chars).sum();
                seen += r_chars;
                vertices_after = report.vertex_count_after;
                per_req.push(ReqRow {
                    trial,
                    save_policy: save_label,
                    chunk_size: *chunk_size,
                    req_index,
                    req_chars: r_chars,
                    elapsed_ms: r_elapsed_s * 1e3,
                    chars_per_sec: r_chars as f64 / r_elapsed_s.max(1e-9),
                    vertices_after,
                });
            }
            let elapsed_s = start.elapsed().as_secs_f64();
            assert_eq!(seen, total_chars);
            let final_save_ms = if do_final_save { env.exec_save() } else { 0.0 };
            rows.push(BenchRow {
                trial,
                case: "D2_seq_chunks",
                save_policy: save_label,
                chunk_size: *chunk_size,
                chunk_count: chunks.len(),
                request_count: chunks.len(),
                elapsed_ms: elapsed_s * 1e3,
                final_save_ms,
                chars_per_sec: total_chars as f64 / elapsed_s.max(1e-9),
                vertices: vertices_after,
            });
            req_rows.extend(per_req);
        }

        // D3 (diagnostic): one Read request containing all chunks.
        if include_d3 {
            for (chunk_size, chunks) in partitions {
                let env = BenchHost::new_with_empty_graph();
                let req = read_request(chunks, save);
                let start = Instant::now();
                let report = env.exec_read(req);
                let elapsed_s = start.elapsed().as_secs_f64();
                let seen: usize = report.inputs.iter().map(|i| i.chars).sum();
                assert_eq!(seen, total_chars);
                let final_save_ms = if do_final_save { env.exec_save() } else { 0.0 };
                rows.push(BenchRow {
                    trial,
                    case: "D3_read_set_diag",
                    save_policy: save_label,
                    chunk_size: *chunk_size,
                    chunk_count: chunks.len(),
                    request_count: 1,
                    elapsed_ms: elapsed_s * 1e3,
                    final_save_ms,
                    chars_per_sec: total_chars as f64 / elapsed_s.max(1e-9),
                    vertices: report.vertex_count_after,
                });
            }
        }
    }
}

fn main() {
    init_minimal_telemetry();
    let cfg = parse_args();
    let (corpus_id, text, total_chars) = load_corpus(&cfg);
    let chunk_sizes = cfg
        .chunks
        .unwrap_or_else(|| default_chunk_sizes(total_chars));
    let partitions: Vec<(usize, Vec<String>)> = chunk_sizes
        .iter()
        .map(|&chunk_size| {
            let chunks = partition_chars(&text, chunk_size);
            assert_eq!(
                chunks.concat(),
                text,
                "partition of chunk_size={chunk_size} did not reconstruct corpus"
            );
            (chunk_size, chunks)
        })
        .collect();

    let mut rows = Vec::new();
    let mut req_rows = Vec::new();

    match cfg.save {
        SaveModeArg::Defer => run_policy(
            &text,
            total_chars,
            &partitions,
            cfg.runs,
            cfg.include_d3,
            SavePolicy::Defer,
            "defer",
            &mut rows,
            &mut req_rows,
        ),
        SaveModeArg::Normal => run_policy(
            &text,
            total_chars,
            &partitions,
            cfg.runs,
            cfg.include_d3,
            SavePolicy::Auto,
            "auto",
            &mut rows,
            &mut req_rows,
        ),
        SaveModeArg::Both => {
            run_policy(
                &text,
                total_chars,
                &partitions,
                cfg.runs,
                cfg.include_d3,
                SavePolicy::Defer,
                "defer",
                &mut rows,
                &mut req_rows,
            );
            run_policy(
                &text,
                total_chars,
                &partitions,
                cfg.runs,
                cfg.include_d3,
                SavePolicy::Auto,
                "auto",
                &mut rows,
                &mut req_rows,
            );
        },
    }

    // Write aggregate CSV.
    let csv_path = resolve_output_path(&cfg.csv_path);
    let mut csv = create_csv(&csv_path);
    writeln!(
        csv,
        "corpus,total_chars,trial,case,save_policy,chunk_size,chunk_count,request_count,elapsed_ms,final_save_ms,chars_per_sec,vertices"
    )
    .unwrap();
    for r in &rows {
        writeln!(
            csv,
            "{},{},{},{},{},{},{},{},{:.3},{:.3},{:.1},{}",
            corpus_id,
            total_chars,
            r.trial,
            r.case,
            r.save_policy,
            r.chunk_size,
            r.chunk_count,
            r.request_count,
            r.elapsed_ms,
            r.final_save_ms,
            r.chars_per_sec,
            r.vertices
        )
        .unwrap();
    }
    csv.flush().unwrap();

    // Write per-request CSV for D2.
    let req_csv_path = sibling_csv(&csv_path, "requests");
    let mut req_csv = create_csv(&req_csv_path);
    writeln!(
        req_csv,
        "corpus,total_chars,trial,case,save_policy,chunk_size,req_index,req_chars,elapsed_ms,chars_per_sec,vertices_after"
    )
    .unwrap();
    for r in &req_rows {
        writeln!(
            req_csv,
            "{},{},{},D2_seq_chunks,{},{},{},{},{:.3},{:.1},{}",
            corpus_id,
            total_chars,
            r.trial,
            r.save_policy,
            r.chunk_size,
            r.req_index,
            r.req_chars,
            r.elapsed_ms,
            r.chars_per_sec,
            r.vertices_after
        )
        .unwrap();
    }
    req_csv.flush().unwrap();

    // Print summary table grouped by (save_policy, case, chunk_size).
    let mut groups: BTreeMap<(&'static str, &'static str, usize, usize, usize), Vec<&BenchRow>> =
        BTreeMap::new();
    for r in &rows {
        groups
            .entry((r.save_policy, r.case, r.chunk_size, r.chunk_count, r.request_count))
            .or_default()
            .push(r);
    }

    println!(
        "daemon read_chunking: corpus={} total_chars={} runs={}",
        corpus_id, total_chars, cfg.runs
    );
    println!(
        "{:<6} {:<18} {:>10} {:>6} {:>5} {:>11} {:>21} {:>10} {:>11} {:>9}",
        "save",
        "case",
        "chunk_size",
        "chunks",
        "reqs",
        "median_ms",
        "min..max_ms",
        "save_ms",
        "chars/s",
        "vertices"
    );
    for ((save_policy, case, chunk_size, chunk_count, req_count), group) in groups {
        let times: Vec<f64> = group.iter().map(|r| r.elapsed_ms).collect();
        let saves: Vec<f64> = group.iter().map(|r| r.final_save_ms).collect();
        let med_ms = median(&times);
        let min_ms = times.iter().copied().fold(f64::INFINITY, f64::min);
        let max_ms = times.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let med_save = median(&saves);
        let med_cps = total_chars as f64 / (med_ms / 1e3).max(1e-9);
        let vertices = group.last().unwrap().vertices;
        println!(
            "{:<6} {:<18} {:>10} {:>6} {:>5} {:>11.2} {:>9.2}..{:<10.2} {:>10.2} {:>11.0} {:>9}",
            save_policy,
            case,
            chunk_size,
            chunk_count,
            req_count,
            med_ms,
            min_ms,
            max_ms,
            med_save,
            med_cps,
            vertices
        );
    }
    println!(
        "csv: {} (requests: {})",
        csv_path.display(),
        req_csv_path.display()
    );
}
