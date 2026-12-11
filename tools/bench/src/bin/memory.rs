//! Heap memory benchmark: peak heap growth during a read and heap retained by
//! the committed graph afterwards, measured with a counting `#[global_allocator]`
//! without `test-api` validation overhead.
//!
//! Kept as a separate binary (`--bin memory`) so the counting allocator never
//! perturbs wall-clock timings of `context-bench`.

use std::{
    alloc::{
        GlobalAlloc,
        Layout,
        System,
    },
    sync::atomic::{
        AtomicUsize,
        Ordering::Relaxed,
    },
};

use clap::Parser;
use context_bench::common::load_fixture_scenarios;
use context_read::read;
use context_trace::positioned::PositionedGraphRef;

struct Counting;

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn grow(size: usize) {
    let now = CURRENT.fetch_add(size, Relaxed) + size;
    PEAK.fetch_max(now, Relaxed);
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(
        &self,
        layout: Layout,
    ) -> *mut u8 {
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            grow(layout.size());
        }
        pointer
    }

    unsafe fn dealloc(
        &self,
        pointer: *mut u8,
        layout: Layout,
    ) {
        unsafe { System.dealloc(pointer, layout) };
        CURRENT.fetch_sub(layout.size(), Relaxed);
    }

    unsafe fn realloc(
        &self,
        pointer: *mut u8,
        layout: Layout,
        size: usize,
    ) -> *mut u8 {
        let moved = unsafe { System.realloc(pointer, layout, size) };
        if !moved.is_null() {
            CURRENT.fetch_sub(layout.size(), Relaxed);
            grow(size);
        }
        moved
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

#[derive(Debug, Parser)]
#[command(
    name = "memory",
    about = "Peak and retained heap bytes during reads (counting global allocator)"
)]
struct Args {
    /// Periodic `abc^n x` sizes to measure.
    #[arg(long, value_delimiter = ',', default_values_t = [64, 256, 512])]
    periodic: Vec<usize>,
    /// Skip the fixture corpus aggregate row.
    #[arg(long)]
    no_corpus: bool,
}

fn measure(inputs: &[String]) -> (usize, usize) {
    let before = CURRENT.load(Relaxed);
    PEAK.store(before, Relaxed);
    let graph = PositionedGraphRef::default();
    for input in inputs {
        read(&graph, input.chars());
    }
    let peak = PEAK.load(Relaxed) - before;
    let retained = CURRENT.load(Relaxed) - before;
    drop(graph);
    (peak, retained)
}

fn row(
    case: &str,
    inputs: &[Vec<String>],
) {
    let (mut peak, mut retained) = (0, 0);
    for inputs in inputs {
        let (p, r) = measure(inputs);
        peak = peak.max(p);
        retained += r;
    }
    println!(
        "| {case} | {:.1} | {:.1} |",
        peak as f64 / 1024.0,
        retained as f64 / 1024.0
    );
}

fn main() {
    let args = Args::parse();
    println!("| Input | Peak growth (KiB) | Retained (KiB) |");
    println!("|---|---|---|");
    if !args.no_corpus {
        let corpus: Vec<Vec<String>> = load_fixture_scenarios()
            .into_iter()
            .map(|scenario| scenario.inputs)
            .collect();
        row("corpus (max peak, total retained)", &corpus);
    }
    for n in args.periodic {
        let case = format!("abc^{n} x");
        row(&case, &[vec![format!("{}x", "abc".repeat(n))]]);
    }
}
