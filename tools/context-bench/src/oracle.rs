//! Speedup of the incremental reader over the n-gram oracle
//! (`ngrams::graph::parse_corpus`), without `test-api` validation overhead.

use std::{
    io::Write,
    hint::black_box,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{
            AtomicBool,
            Ordering,
        },
        mpsc::{
            self,
            RecvTimeoutError,
        },
    },
    thread,
    time::{
        Duration,
        Instant,
    },
};

use clap::Args;
use context_read::read;
use context_trace::positioned::PositionedGraphRef;
use ngrams::graph::{
    Corpus,
    Status,
    StatusHandle,
    parse_corpus,
    traversal::pass::CancelReason,
};
use rand::{
    Rng,
    SeedableRng,
    rngs::StdRng,
};

use crate::common::{
    create_csv,
    load_fixture_scenarios,
    resolve_output_path,
    results_dir,
};

const REPEAT_BELOW: Duration = Duration::from_secs(1);
const MAX_SAMPLES: usize = 10;

#[derive(Debug, Args)]
pub struct OracleArgs {
    /// Per-run time budget in seconds (`none` or `0` disables the timeout).
    #[arg(long, env = "CONTEXT_BENCH_BUDGET", default_value = "30")]
    pub budget: String,
    /// Disable the per-run timeout budget.
    #[arg(long)]
    pub no_timeout: bool,
    /// Only run cases whose name contains this substring.
    #[arg(long)]
    pub filter: Option<String>,
    /// Output CSV path (defaults to target/bench-results/oracle_speedup.csv).
    #[arg(long)]
    pub csv: Option<PathBuf>,
}

fn parse_budget(
    value: &str,
    no_timeout: bool,
) -> Option<Duration> {
    if no_timeout {
        return None;
    }
    match value.trim() {
        "none" | "0" | "inf" => None,
        secs => Some(Duration::from_secs_f64(
            secs.parse()
                .unwrap_or_else(|_| panic!("invalid --budget value `{secs}`")),
        )),
    }
}

#[derive(Clone, Copy)]
enum Outcome {
    Done(Duration),
    TimedOut(Duration),
    Skipped,
}

fn run_oracle(
    inputs: &[String],
    budget: Option<Duration>,
) -> Outcome {
    let cancel = Arc::new(AtomicBool::new(false));
    let (done, finished) = mpsc::channel::<()>();
    let watchdog = budget.map(|budget| {
        let cancel = cancel.clone();
        thread::spawn(move || {
            if let Err(RecvTimeoutError::Timeout) = finished.recv_timeout(budget) {
                cancel.store(true, Ordering::SeqCst);
            }
        })
    });
    let start = Instant::now();
    let result = parse_corpus(
        Corpus::new("oracle_speedup", inputs),
        StatusHandle::from(Status::new(inputs)),
        cancel,
    );
    let elapsed = start.elapsed();
    drop(done);
    if let Some(watchdog) = watchdog {
        watchdog.join().expect("watchdog");
    }
    match result {
        Ok(parsed) => {
            black_box(parsed);
            Outcome::Done(elapsed)
        },
        Err(CancelReason::Cancelled) => Outcome::TimedOut(elapsed),
        Err(error) => panic!("oracle failed: {error:?}"),
    }
}

fn sample(mut run: impl FnMut() -> Outcome) -> Outcome {
    let first = match run() {
        Outcome::Done(time) => time,
        other => return other,
    };
    let mut times = vec![first];
    let mut total = first;
    while first < REPEAT_BELOW && times.len() < MAX_SAMPLES && total < 2 * REPEAT_BELOW {
        match run() {
            Outcome::Done(time) => {
                total += time;
                times.push(time);
            },
            other => return other,
        }
    }
    times.sort();
    Outcome::Done(times[times.len() / 2])
}

fn time_read(
    graph: &PositionedGraphRef,
    inputs: &[String],
    budget: Option<Duration>,
) -> Outcome {
    let start = Instant::now();
    for input in inputs {
        black_box(read(graph, input.chars()));
    }
    let elapsed = start.elapsed();
    match budget {
        Some(budget) if elapsed > budget => Outcome::TimedOut(elapsed),
        _ => Outcome::Done(elapsed),
    }
}

struct Case {
    series: String,
    size: String,
    inputs: Vec<String>,
}

impl Case {
    fn new(
        series: impl ToString,
        size: impl ToString,
        inputs: Vec<String>,
    ) -> Self {
        Self {
            series: series.to_string(),
            size: size.to_string(),
            inputs,
        }
    }

    fn name(&self) -> String {
        format!("{}/{}", self.series, self.size)
    }
}

struct Row {
    name: String,
    atoms: usize,
    read: Outcome,
    oracle: Outcome,
}

fn random_text(
    rng: &mut StdRng,
    len: usize,
    alphabet: u8,
) -> String {
    (0..len)
        .map(|_| (b'a' + rng.random_range(0..alphabet)) as char)
        .collect()
}

fn cases() -> Vec<Case> {
    let mut cases: Vec<Case> = load_fixture_scenarios()
        .into_iter()
        .map(|scenario| Case::new("corpus", scenario.name, scenario.inputs))
        .collect();
    for n in [16, 32, 64, 128, 256, 512] {
        cases.push(Case::new(
            "periodic/abc^n_x",
            n,
            vec![format!("{}x", "abc".repeat(n))],
        ));
    }
    let mut rng = StdRng::seed_from_u64(0x5eed);
    for len in [64, 128, 256, 512, 1024, 2048] {
        cases.push(Case::new("random/k4", len, vec![random_text(&mut rng, len, 4)]));
    }
    let mut rng = StdRng::seed_from_u64(0xa99e);
    let inputs: Vec<String> = (0..64).map(|_| random_text(&mut rng, 64, 4)).collect();
    for n in [2, 4, 8, 16, 32, 64] {
        cases.push(Case::new("multi/k4_len64", n, inputs[..n].to_vec()));
    }
    cases
}

fn format_outcome(outcome: Outcome) -> String {
    match outcome {
        Outcome::Done(time) => format!("{time:.2?}"),
        Outcome::TimedOut(time) => format!(">{time:.1?} (timeout)"),
        Outcome::Skipped => "skipped".into(),
    }
}

fn speedup(row: &Row) -> String {
    match (row.read, row.oracle) {
        (Outcome::Done(read), Outcome::Done(oracle)) => {
            format!("{:.1}x", oracle.as_secs_f64() / read.as_secs_f64())
        },
        (Outcome::Done(read), Outcome::TimedOut(oracle)) => {
            format!(">={:.1}x", oracle.as_secs_f64() / read.as_secs_f64())
        },
        _ => "-".into(),
    }
}

pub fn run(args: OracleArgs) {
    let budget = parse_budget(&args.budget, args.no_timeout);
    let csv_path = args
        .csv
        .map(|p| resolve_output_path(&p))
        .unwrap_or_else(|| results_dir().join("oracle_speedup.csv"));

    match budget {
        Some(b) => println!("budget per run: {b:?}"),
        None => println!("budget per run: unlimited"),
    }
    println!(
        "{:<40} {:>8} {:>20} {:>20} {:>10}",
        "case", "atoms", "read", "oracle", "speedup"
    );

    let mut csv = create_csv(&csv_path);
    writeln!(csv, "case,atoms,read_s,oracle_s,oracle_timeout,speedup").unwrap();

    let mut stopped: Vec<(String, bool, bool)> = Vec::new();
    for case in cases() {
        let name = case.name();
        if args.filter.as_ref().is_some_and(|f| !name.contains(f)) {
            continue;
        }
        let escalates = case.series != "corpus";
        let (skip_oracle, skip_read) = stopped
            .iter()
            .find(|(series, ..)| escalates && *series == case.series)
            .map(|&(_, oracle, read)| (oracle, read))
            .unwrap_or_default();

        let read_outcome = if skip_read {
            Outcome::Skipped
        } else {
            sample(|| time_read(&PositionedGraphRef::default(), &case.inputs, budget))
        };
        let oracle_outcome = if skip_oracle {
            Outcome::Skipped
        } else {
            sample(|| run_oracle(&case.inputs, budget))
        };
        let row = Row {
            name,
            atoms: case.inputs.iter().map(|i| i.chars().count()).sum(),
            read: read_outcome,
            oracle: oracle_outcome,
        };
        if escalates {
            let oracle = matches!(row.oracle, Outcome::TimedOut(_) | Outcome::Skipped);
            let read = matches!(row.read, Outcome::TimedOut(_) | Outcome::Skipped);
            if oracle || read {
                stopped.retain(|(series, ..)| *series != case.series);
                stopped.push((case.series.clone(), oracle, read));
            }
        }
        println!(
            "{:<40} {:>8} {:>20} {:>20} {:>10}",
            row.name,
            row.atoms,
            format_outcome(row.read),
            format_outcome(row.oracle),
            speedup(&row),
        );
        let secs = |outcome| match outcome {
            Outcome::Done(time) | Outcome::TimedOut(time) => {
                format!("{:.6}", Duration::as_secs_f64(&time))
            },
            Outcome::Skipped => String::new(),
        };
        writeln!(
            csv,
            "{},{},{},{},{},{}",
            row.name,
            row.atoms,
            secs(row.read),
            secs(row.oracle),
            matches!(row.oracle, Outcome::TimedOut(_)),
            speedup(&row),
        )
        .unwrap();
    }
    csv.flush().unwrap();
    println!("csv: {}", csv_path.display());
}
