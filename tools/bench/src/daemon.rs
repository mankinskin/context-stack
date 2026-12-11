//! Daemon request-level benchmarks: `daemon chunking` (D1–D3, defer/auto save).

use std::{
    collections::BTreeMap,
    fs,
    io::Write,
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

use clap::{
    Args,
    Subcommand,
    ValueEnum,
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

use crate::common::{
    CorpusArgs,
    create_csv,
    default_chunk_sizes,
    load_corpus,
    median,
    resolve_output_path,
    results_dir,
    sibling_csv,
    spread,
    verified_partitions,
};

const GRAPH_NAME: &str = "bench";

static TELEMETRY_INIT: Once = Once::new();
static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Subcommand)]
pub enum DaemonCommand {
    /// Compare contiguous (D1), sequential chunked (D2), and multi-input (D3) Read requests.
    Chunking(ChunkingArgs),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SaveModeArg {
    Defer,
    Normal,
    Both,
}

#[derive(Debug, Args)]
pub struct ChunkingArgs {
    #[command(flatten)]
    pub corpus: CorpusArgs,
    /// Save policy to benchmark.
    #[arg(long, value_enum, default_value_t = SaveModeArg::Both)]
    pub save: SaveModeArg,
    /// Skip the diagnostic D3 (single multi-input Read request) case.
    #[arg(long)]
    pub no_d3: bool,
}

pub fn run(cmd: DaemonCommand) {
    match cmd {
        DaemonCommand::Chunking(args) => run_chunking(args),
    }
}

fn init_minimal_telemetry() {
    TELEMETRY_INIT.call_once(|| {
        let subscriber = tracing_subscriber::registry().with(SinkLayer::new());
        let _ = tracing::subscriber::set_global_default(subscriber);
    });
}

struct TempStoreDir(PathBuf);

impl TempStoreDir {
    fn new() -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "context-bench-daemon-{}-{seq}",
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

#[allow(clippy::too_many_arguments)]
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

fn run_chunking(args: ChunkingArgs) {
    init_minimal_telemetry();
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
        .unwrap_or_else(|| results_dir().join("daemon_chunking.csv"));

    let mut rows = Vec::new();
    let mut req_rows = Vec::new();
    let include_d3 = !args.no_d3;

    match args.save {
        SaveModeArg::Defer => run_policy(
            &loaded.text,
            loaded.chars,
            &partitions,
            args.corpus.runs,
            include_d3,
            SavePolicy::Defer,
            "defer",
            &mut rows,
            &mut req_rows,
        ),
        SaveModeArg::Normal => run_policy(
            &loaded.text,
            loaded.chars,
            &partitions,
            args.corpus.runs,
            include_d3,
            SavePolicy::Auto,
            "auto",
            &mut rows,
            &mut req_rows,
        ),
        SaveModeArg::Both => {
            run_policy(
                &loaded.text,
                loaded.chars,
                &partitions,
                args.corpus.runs,
                include_d3,
                SavePolicy::Defer,
                "defer",
                &mut rows,
                &mut req_rows,
            );
            run_policy(
                &loaded.text,
                loaded.chars,
                &partitions,
                args.corpus.runs,
                include_d3,
                SavePolicy::Auto,
                "auto",
                &mut rows,
                &mut req_rows,
            );
        },
    }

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
            loaded.label,
            loaded.chars,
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
            loaded.label,
            loaded.chars,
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

    let mut groups: BTreeMap<(&'static str, &'static str, usize, usize, usize), Vec<&BenchRow>> =
        BTreeMap::new();
    for r in &rows {
        groups
            .entry((r.save_policy, r.case, r.chunk_size, r.chunk_count, r.request_count))
            .or_default()
            .push(r);
    }

    println!(
        "daemon chunking: corpus={} total_chars={} runs={}",
        loaded.label, loaded.chars, args.corpus.runs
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
        let (med_ms, min_ms, max_ms) = spread(&times);
        let med_save = median(&saves);
        let med_cps = loaded.chars as f64 / (med_ms / 1e3).max(1e-9);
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
