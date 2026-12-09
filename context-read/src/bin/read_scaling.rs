//! Reader scaling harness (reader scaling plan, task S0): time one long read
//! or a fixed read into a pre-read graph, optionally dump the committed
//! graph (content-keyed interchange JSON) or the per-step progress trace.
//!
//! ```sh
//! cargo run --release -p context-read --features scaling --bin read_scaling -- \
//!     /tmp/corpus.txt input 32000 --dump /tmp/32k.json --trace /tmp/32k.csv
//! cargo run --release -p context-read --features scaling --bin read_scaling -- \
//!     /tmp/corpus.txt graph 128000
//! ```

use std::{
    io::Write,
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

const USAGE: &str =
    "read_scaling <corpus> input <n> [--dump <file>] [--trace <file>] | <corpus> graph <n>";
const GRAPH_CHUNK: usize = 2000;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [corpus, mode, n, options @ ..] = args.as_slice() else {
        panic!("{}", USAGE);
    };
    let corpus: Vec<char> = std::fs::read_to_string(corpus)
        .expect("reading the corpus")
        .chars()
        .collect();
    let n: usize = n.parse().expect(USAGE);
    assert!(n <= corpus.len(), "the corpus has only {} chars", corpus.len());
    let option = |name: &str| {
        options
            .iter()
            .position(|option| option == name)
            .map(|i| options.get(i + 1).expect(USAGE).clone())
    };
    match mode.as_str() {
        "input" => input(&corpus[..n], option("--dump"), option("--trace")),
        "graph" => graph(&corpus, n),
        _ => panic!("{}", USAGE),
    }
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
