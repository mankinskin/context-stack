# Plan: Reduce Telemetry & Step-Signaling Overhead

**Date:** 2026-12-11
**Status:** done (T1 + T2 implemented; T3 inner-span gating tested and reverted as no-op)
**Baseline:** [20261210_PLAN_READ_CHUNKING_BENCHMARK.md](../../../context-read/agents/plans/20261210_PLAN_READ_CHUNKING_BENCHMARK.md) §7 (64k repo-markdown corpus, release, no `test-api`)
- Uninstrumented `Reader::read` (`R1_contiguous`): **1,173.67 ms** (54,530 ch/s)
- `Reader::read` with `ReadStep` sink (`R1 --steps`): **2,200.10 ms** (**+87%**, +1,026 ms)
- Daemon `Host::execute` (`D1_contiguous`, `CaptureConfig::Off`): **2,616.88 ms** (**+123%**, +1,443 ms)

---

## 1. Problem Statement

The single-mechanism telemetry architecture (`tracing` + `context_telemetry::SinkLayer`) is structurally sound, but attaching a lightweight progress/step sink currently more than doubles read wall time even when trace capture is `Off`.

Four compounding bottlenecks cause this overhead:

1. **Unfiltered global admission in `SinkLayer` (primary bottleneck):**
   - `Admission::enabled` (`context-telemetry/src/layer.rs`) returns `metadata.is_span() || attached_spans != 0`, ignoring `target`, `level`, `name`, and `spans`.
   - Attaching *any* sink (even one wanting only `ReadStep` with `spans: false`) enables **every** inner-loop `TRACE`/`DEBUG` signal (`SearchCompare`, `SearchParent`, `SearchStart`, `SearchMatch`, `InsertSplit`, `InsertJoin`, `GraphAtom`, `GraphCommit`, `ReadExpand`) and runs `RoutingLayer::span_record` on **every** inner `debug_span!` (`on_new_span`, `on_enter`, `on_exit`, `on_close`).
   - Every one of those calls evaluates its fields, enters `RoutingLayer`, walks `span.scope()` up every ancestor span, acquires read locks on each span's `extensions()`, and only then discards the event.
2. **No event-name filtering in `Interest`:**
   - `ReadExpand` and `ReadStep` share `target = "context::read"` and `level = TRACE`.
   - Both `Interest::signal::<ReadStep>()` and the daemon's `RequestProgress` (`INTEREST` in `context-daemon/src/host/request.rs`) admit every `ReadExpand` probe, build a full `Record`, and discard it only inside `decode`.
3. **Heavy per-event allocations and syscalls:**
   - `Record::new` calls `SystemTime::now()` and allocates `thread::current().name().map(str::to_owned)` on every matching event.
   - `FieldVisitor` inserts into a heap-allocated `BTreeMap<&'static str, Field>` (8 fields per `ReadStep`).
   - `dispatch_to_scope` allocates a `Vec<Arc<dyn Sink>>` and clones `Arc`s on every event.
   - `StepKind::as_value` allocates `format!("expansion:{postfix}:{expansion}")`, `FieldVisitor::record_str` clones it again, and `StepKind::parse` splits it into a `Vec<&str>` and parses integers back out — even though `RequestProgress` never reads `StepKind`.
4. **Inner `debug_span!` slab churn & per-step daemon progress work:**
   - `Admission::callsite_enabled` returns `CallsiteInterest::always()` for all spans so `Registry` creates/enters/exits inner `debug_span!`s (`search`, `lookup`, `insert`, `forward`) even when no sink wants spans.
   - `RequestProgress::record` locks `Mutex<WorkTracker>`, calls `Instant::now()`, decodes full `ReadStep`, and updates `Reading::credit` on all ~19.7k steps.

---

## 2. Invariants That Must Be Preserved

1. **Single telemetry mechanism:** All signals remain `tracing` events/spans at the callsite; no callbacks or observer parameters added to `context-read`, `context-search`, or `context-insert`.
2. **Concurrent callsite registration safety (`context-telemetry/tests/callsite_race.rs`):** `Admission::callsite_enabled` MUST keep returning `CallsiteInterest::sometimes()` for events (never dynamically caching `CallsiteInterest::never()` via `rebuild_interest_cache()`), so concurrent `attach()` + callsite registration cannot cache a stale `never()`. All dynamic event filtering happens in `Admission::enabled`.
3. **Span attachment before sink registration (`context-telemetry/tests/callsite_interest.rs`):** Creating a span (e.g. `info_span!("request")` or `debug_span!("request")`) and then calling `attach(&span, ...)` or `record_current(...)` inside it must continue to work.
4. **Trace capture fidelity (`CaptureConfig::On`, `trace/v1`):** When a trace sink with `Interest::all()` (or `spans: true`) is attached, all events, spans, `busy_ns`/`idle_ns`, timestamps, and thread names remain identical.
5. **File size rule:** Keep `.rs` files in `context-daemon` ≤500 lines and preserve public re-exports.

---

## 3. Staged Implementation Plan

Each stage ends with a `context-bench` release measurement on the 64k corpus (`read compare --steps` and `daemon chunking --chars 64000`) so we attribute each speedup to its exact change and stop if diminishing returns are reached.

### Stage T1 — Interest-aware `Admission` & `span_sinks` fast path (`context-telemetry`, `context-daemon`)

**Goal:** Reject unsubscribed events in `Admission::enabled` before field evaluation and skip `span_record` completely when no sink wants spans.

1. **Add optional `names` filter to `Interest` (`context-telemetry/src/sink.rs`):**
   - Add `pub names: &'static [&'static str]` to `Interest` (empty = all names).
   - `Interest::signal::<S>()` sets `names: &[S::NAME]`.
   - `Interest::all()` sets `names: &[]`.
   - Update `Interest::matches(self, metadata)` to check `self.names.is_empty() || self.names.contains(&metadata.name())`.
   - Update the 5 direct `Interest { ... }` literals across `context-telemetry` and `context-daemon`:
     - `context-daemon/src/host/request.rs`: list the 6 consumed signal names (`read.set`, `read.sequence`, `read.step`, `read.done`, `request.created`, `request.saving`) so `ReadExpand` is excluded at admission.
     - `context-daemon/src/host/delivery/mod.rs`: set `names` to the delivery signal names.
     - `context-daemon/src/host/request_trace.rs`, `live_trace.rs`, `tests/mod.rs`, `callsite_race.rs`: `names: &[]` (or `..Interest::all()`).
2. **Track active interest summary in `RoutingState` (`context-telemetry/src/layer.rs`):**
   - Maintain a compact, lock-free (or read-optimized `RwLock<ActiveInterests>` + atomic fast-path counters) summary updated on `attach()` and `on_close()`:
     - `attached_spans: AtomicUsize` (0 → immediate `false` for all events)
     - `span_sinks: AtomicUsize` (count of attached sinks with `interest.spans == true`; 0 → `RoutingLayer::span_record` returns immediately in 1 atomic load!)
     - `wildcard_level: AtomicU8` (max level among sinks with `targets.is_empty()` and `names.is_empty()`, e.g. `Interest::all()`, encoded `0 = none, 1 = ERROR .. 5 = TRACE`)
     - `max_event_level: AtomicU8` (global max level across all attached sinks; rejects events above `max_event_level` in 1 atomic load)
     - Active non-wildcard interest set (small ref-counted `Vec<(Interest, usize)>` behind an `RwLock` or `arc-swap`/copy-on-write snapshot — typically 1–3 entries in steady state):
       - In `Admission::enabled(metadata, _)`:
         1. If `metadata.is_span()` → `true` (preserves span creation for later `attach`).
         2. If `attached_spans == 0` → `false`.
         3. If `level > max_event_level` → `false`.
         4. If `level <= wildcard_level` → `true`.
         5. Check the active interest list: `any(|interest| interest.matches(metadata))`.
   - **Why this is fast:** For `SearchCompare` / `SearchParent` / `InsertSplit` / `InsertJoin` / `ReadExpand`, `Admission::enabled` does 2–3 atomic loads + a 1–2 entry linear scan over static `&str` slices and returns `false` **before** field evaluation, `on_event`, or `span.scope()`.
3. **Tests:**
   - Add unit/integration tests in `context-telemetry` verifying:
     - Attaching `Interest::signal::<A>()` does **not** evaluate field `Debug` probes on signal `B` (same target, different name) or on another target.
     - Attaching a `spans: false` sink skips `span_record` while a `spans: true` sink still records all span lifecycle events.
     - Existing `callsite_interest.rs` and `callsite_race.rs` continue to pass unchanged.
4. **Benchmark checkpoint:** Re-run `read compare --steps` and `daemon chunking` (64k, 3 runs) and record numbers.

---

### Stage T2 — Eliminate per-event heap allocations & syscalls (`context-telemetry`, `context-read`, `context-daemon`)

**Goal:** Make the ~19.7k `ReadStep` events that *do* pass admission near-zero-allocation.

1. **Stack-backed `dispatch_to_scope` (`context-telemetry/src/layer.rs`):**
   - Replace `let mut sinks = Vec::new();` with a tiny stack buffer (e.g. `smallvec::SmallVec<[Arc<dyn Sink>; 4]>` or a 2-slot inline array falling back to `Vec`) so single-sink dispatch does zero heap allocations.
2. **Lighter `Fields` storage (`context-telemetry/src/fields.rs`):**
   - Check whether `Fields` (`pub type Fields = BTreeMap<&'static str, Field>`) is part of a public API that requires `BTreeMap` or only `.get(...)` / `.iter()` / `Serialize`.
   - If callers only use `.get`, `.iter`, `.len`, `.is_empty`, and `Serialize` (JSON object), wrap a stack-backed `SmallVec<[(&'static str, Field); 8]>` in a `Fields` newtype with `get(&str)`, `insert(&'static str, Field)`, `iter()`, and `Serialize` (serializing as a map, preserving JSON output identically) — zero heap allocations for all signals with ≤8 fields (including `ReadStep`!).
3. **Avoid per-event `thread::current().name().to_owned()` and unnecessary `SystemTime::now()` (`context-telemetry/src/sink.rs`):**
   - Cache the current thread's name in a `thread_local!` (`Option<Arc<str>>` or `&'static str` / `Arc<str>`), changing `Record.thread` to `Option<Arc<str>>` (cheap `Arc::clone`, zero heap allocs per event) or keeping `Option<String>` only when serializing.
   - Evaluate whether `Record.at` (`SystemTime::now()`) is measurable at 19.7k calls (~0.5–1 ms on Linux vDSO — likely negligible, so only optimize if profiling shows it matters).
4. **Zero-allocation `StepKind` decoding for progress (`context-daemon/src/work/transition.rs`, `context-read/src/signals.rs`):**
   - In `Event::decode` (`context-daemon/src/work/transition.rs`), for `ReadStep::NAME`, read only `sequence` and `root` from `record.fields` directly instead of calling full `ReadStep::decode(record)` (which allocates `Vec<&str>` and parses `StepKind`).
   - Optionally (if `StepKind::as_value` `format!` still shows up in profiling): keep `ReadStep` fields flat (e.g., `kind: &'static str` + `postfix: Option<usize>` + `expansion: Option<usize>`, or a custom `Value` formatter) — check `ts_rs` / trace schema impact first before changing the wire format of `read.step`.
5. **Benchmark checkpoint:** Re-run `read compare --steps` and `daemon chunking` (64k, 3 runs) and compare against T1.

---

### Stage T3 — Inner `debug_span!` overhead & `RequestProgress` hot path (`context-telemetry`, `context-daemon`)

**Goal:** Close any remaining gap between `R1` (1,174 ms), `R1 --steps`, and `D1` (2,617 ms) discovered after T1 and T2.

1. **Measure inner `debug_span!` Registry cost:**
   - After T1+T2, if `R1 --steps` is still noticeably slower than uninstrumented `R1` (1,174 ms), the remaining delta is `tracing_subscriber::Registry` creating/entering/exiting inner `debug_span!`s (`search`, `lookup`, `insert`, `forward`) because `Admission::callsite_enabled` returns `CallsiteInterest::always()` for all spans.
   - **Targeted fix (only if T1+T2 measurement justifies it):**
     - Scope `Admission::callsite_enabled` for spans so inner algorithm spans (`target` starting with `context::search`, `context::insert`, `context::read` at `DEBUG`/`TRACE`, which never host attached sinks) return `CallsiteInterest::sometimes()`, and in `Admission::enabled` only enable them when `span_sinks != 0`!
     - Root/container spans (`context::host`, `context::request`, or any span at `INFO`+, or tests' `debug_span!("request")` with non-algorithm targets) stay enabled so `attach(&span, ...)` and `record_current(...)` always succeed.
     - Verify `callsite_interest.rs`, `callsite_race.rs`, `trace_coverage.rs`, and all daemon trace tests pass.
2. **Lighten `RequestProgress::record` (`context-daemon/src/host/progress.rs`, `context-daemon/src/work/reading.rs`):**
   - Only if T1+T2 shows a meaningful remaining gap between `R1 --steps` and `D1`:
     - Avoid calling `self.clock.now()` + `curve.predict` on every single `ReadStep` (e.g., throttle `credit` clock/curve recalculation to once per ≥64 chars or keep `done` in an atomic / lightweight update and recompute `remaining` on snapshot/query).
3. **Final benchmark checkpoint & plan summary:**
   - Record full T1 / T2 / T3 before-and-after tables in §5 below and in `context-read/agents/plans/20261210_PLAN_READ_CHUNKING_BENCHMARK.md`.

---

## 4. Verification Checklist

- `cargo test -p context-telemetry` (including `callsite_interest`, `callsite_race`, `guard`)
- `cargo test -p context-read` (including `trace_coverage`)
- `cargo test -p context-daemon` (including `telemetry`, host progress & delivery tests, acceptance tests)
- `cargo run --release -p context-bench -- read compare 64000 --chunks 1000,4000,16000 --runs 3`
- `cargo run --release -p context-bench -- read compare 64000 --chunks 1000,4000,16000 --runs 3 --steps`
- `cargo run --release -p context-bench -- daemon chunking --chars 64000 --chunks 1000,4000,16000 --runs 3`
- Target outcome: `R1 --steps` and `D1_contiguous` within **~5–15%** of uninstrumented `R1` (1,174 ms), down from **+87%** and **+123%**.

---

## 5. Results Log

| Stage | `R1` uninst (ms) | `R1 --steps` (ms) | vs `R1` | `D1 defer` (ms) | vs `R1` | Notes |
|---|---:|---:|---:|---:|---:|---|
| Baseline (2026-12-10) | 1,173.67 | 2,200.10 | 1.87× | 2,616.88 | 2.23× | Unfiltered `Admission::enabled` + `ReadExpand` + allocs |
| After T1 | 1,168.11 | 1,418.36 | 1.21× | 1,318.74 | 1.13× | Interest-aware `Admission` (atomic level/target/name bitmasks), `names` filter, `span_sinks` fast path |
| After T2 | 1,168.11 | 1,388.23 | 1.19× | 1,328.86 | 1.14× | Stack-backed `dispatch_to_scope` & `Fields`, `thread_local!` `Arc<str>` thread name, lean `Event::decode` |
| T3 probe (reverted) | — | 1,438.45 | — | 1,347.82 | — | Inner algorithm `debug_span!` gating gave no measurable win; reverted to keep `context-telemetry` target-agnostic |
| Final sweep (T1+T2) | 1,209.03 | 1,420.31 | 1.17× | 1,354.37 (`auto`: 1,347.57) | 1.12× | `D2` 1k/4k/16k: `defer` 1,439 / 1,419 / 1,422 ms; `auto` 1,499 / 1,416 / 1,395 ms |

Notes on remaining ~12% (`D1`) / ~17% (`R1 --steps`):
- `D1` is now within **+12%** of uninstrumented `R1` (~145 ms across 64k chars), which is largely the baseline cost of `tracing`'s `CallsiteInterest::sometimes()` check across inner-loop events (required by `callsite_race.rs`).
- `R1 --steps` is slightly higher than `D1` (~1,420 ms vs ~1,350 ms) because `tools/bench/src/reader.rs` initializes `context_telemetry::test::init()`, which installs a `Console` `EnvFilter` layer in addition to `SinkLayer`.
