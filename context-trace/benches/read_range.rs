//! Range reads (transport scope plan S4): the shared covering descent
//! [`read_range`] against the former `Navigate::read_interval` body (a
//! scan of each composition from its first occurrence) and against the
//! descent of `context-api`'s `ops::text::read_range` (per-vertex segment
//! lists), for prefixes and for ranges far from the start.
//!
//! No oracle fixture is wider than a few dozen chars, so the graphs are
//! built here: `2^18` distinct atoms (every substring is unique, so any
//! tree of disjoint covers is a valid graph) composed as a wide tree
//! (512 children of 512 atoms) and a nested one (branching 8, depth 6).
//!
//! ```sh
//! cargo bench -p context-trace --features interchange --bench read_range
//! ```

use std::ops::Range;

use context_trace::{
    AtomPosition,
    BaseGraphKind,
    HasVertexIndex,
    VertexIndex,
    Wide,
    positioned::{
        CompositionRead,
        GraphRead,
        NodeRef,
        PositionedGraph,
        VertexRead,
        interchange::PositionedGraphData,
        read_range,
    },
};
use criterion::{
    BenchmarkId,
    Criterion,
    Throughput,
    black_box,
    criterion_group,
    criterion_main,
};

const WIDTH: usize = 1 << 18;

/// The `n`-th distinct char (skipping controls and surrogates).
fn atom(n: usize) -> char {
    let code = 0x100 + n as u32;
    let code = if code >= 0xD800 { code + 0x800 } else { code };
    char::from_u32(code).expect("valid scalar")
}

/// Add the vertex of `atoms[range]` with `branching` disjoint children per
/// level and return its content.
fn tree(
    data: &mut PositionedGraphData,
    atoms: &[char],
    range: Range<usize>,
    branching: usize,
) -> String {
    let content: String = atoms[range.clone()].iter().collect();
    if range.len() == 1 {
        data.vertices.insert(content.clone(), Vec::new());
        return content;
    }
    let step = range.len().div_ceil(branching);
    let cover = (range.start..range.end)
        .step_by(step)
        .map(|start| {
            let child = tree(data, atoms, start..(start + step).min(range.end), branching);
            (start - range.start, child)
        })
        .collect();
    data.vertices.insert(content.clone(), cover);
    content
}

/// The graph of [`tree`] over [`WIDTH`] atoms and its root, checked to
/// read back the atoms.
fn graph(branching: usize) -> (PositionedGraph, VertexIndex) {
    let atoms: Vec<char> = (0..WIDTH).map(atom).collect();
    let mut data = PositionedGraphData::default();
    tree(&mut data, &atoms, 0..WIDTH, branching);
    let graph = PositionedGraph::from_interchange(&data).expect("valid graph");
    let root = graph
        .vertices()
        .find(|vertex| vertex.width().0 == WIDTH)
        .expect("root")
        .vertex_index();
    root_check(&graph, root, &atoms);
    (graph, root)
}

fn root_check(
    graph: &PositionedGraph,
    root: VertexIndex,
    atoms: &[char],
) {
    let mut read = Vec::new();
    read_range(graph.vertex(root).unwrap(), 0..WIDTH, &mut read);
    assert_eq!(read, atoms);
}

/// The former `Navigate::read_interval` body (`read_into`): every
/// composition is scanned from its first occurrence.
fn scan<'a, V: VertexRead<'a, Kind = BaseGraphKind>>(
    vertex: V,
    range: Range<usize>,
    atoms: &mut Vec<char>,
) {
    if range.is_empty() {
        return;
    }
    match vertex.node().composite() {
        None => atoms.push(*vertex.node().atom().expect("not composite")),
        Some(composition) => {
            let mut next = range.start;
            let mut occurrences = composition.occurrences();
            while next < range.end {
                let Some(occurrence) = occurrences.next() else {
                    break;
                };
                let (start, end) = (occurrence.offset.0, occurrence.end().0);
                if end <= next {
                    continue;
                }
                let to = end.min(range.end);
                let child = vertex
                    .resolve(occurrence.child.index)
                    .expect("child of a stored composition");
                scan(child, next - start..to - start, atoms);
                next = to;
            }
        },
    }
}

/// `context-api`'s `ops::text::read_range`: a binary search per segment
/// and a segment list per visited vertex.
fn api_descent(
    graph: &PositionedGraph,
    index: VertexIndex,
    range: Range<usize>,
    out: &mut Vec<char>,
) {
    let mut stack = vec![(index, range)];
    while let Some((index, range)) = stack.pop() {
        if range.is_empty() {
            continue;
        }
        let vertex = graph.vertex(index).expect("vertex of this graph");
        match vertex.node() {
            NodeRef::Atom(atom) => out.push(*atom),
            NodeRef::Composite(composition) => {
                let mut segments = Vec::new();
                let mut pos = range.start;
                while pos < range.end {
                    let occurrence = composition
                        .covering(AtomPosition::from(pos))
                        .expect("compositions cover every position");
                    let offset: usize = occurrence.offset.into();
                    let stop = range.end.min(offset + occurrence.child.width.0);
                    segments.push((occurrence.child.index, pos - offset..stop - offset));
                    pos = stop;
                }
                stack.extend(segments.into_iter().rev());
            },
        }
    }
}

fn bench(c: &mut Criterion) {
    for (shape, branching) in [("wide", 512), ("nested", 8)] {
        let (graph, root) = graph(branching);
        let vertex = graph.vertex(root).unwrap();
        let mut group = c.benchmark_group(format!("read_range/{shape}"));
        for len in [64, 4096, WIDTH] {
            for (place, start) in [("prefix", 0), ("far", WIDTH - len)] {
                if place == "far" && len == WIDTH {
                    continue;
                }
                let range = start..start + len;
                let id = format!("{place}/{len}");
                group.throughput(Throughput::Elements(len as u64));
                let mut out = Vec::with_capacity(len);
                group.bench_with_input(BenchmarkId::new("scan", &id), &range, |b, range| {
                    b.iter(|| {
                        out.clear();
                        scan(vertex, black_box(range.clone()), &mut out);
                        black_box(out.len())
                    })
                });
                group.bench_with_input(BenchmarkId::new("api_descent", &id), &range, |b, range| {
                    b.iter(|| {
                        out.clear();
                        api_descent(&graph, root, black_box(range.clone()), &mut out);
                        black_box(out.len())
                    })
                });
                group.bench_with_input(BenchmarkId::new("read_range", &id), &range, |b, range| {
                    b.iter(|| {
                        out.clear();
                        read_range(vertex, black_box(range.clone()), &mut out);
                        black_box(out.len())
                    })
                });
            }
        }
        group.finish();
    }
}

criterion_group!(benches, bench);
criterion_main!(benches);
