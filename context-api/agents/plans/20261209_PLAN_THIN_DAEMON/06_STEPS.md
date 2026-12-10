# 06 — Steps, verification, delegation

## 1. Steps

The exact work sites, target shapes, removals and clean-up rules of every
step are in [07_WALKTHROUGH.md](07_WALKTHROUGH.md); a delegated agent gets
its step's section of 07 in the prompt.

Models as requested: **GPT 6.2 Sol** for complex, cross-cutting or
concurrency work; **Claude Sonnet 5.5** for medium, bounded changes with
tests; **GPT 6 Luna** for small or mechanical work (there is no GPT 6.2
Luna; GPT 6 Luna did R1, R2, R6 and R8).

| Step | Change | Files | Tests (each fails without the change) | After | Model |
|------|--------|-------|----------------------------------------|-------|-------|
| A1 | `context-telemetry` core: `signals!`/`emit!`, `Record`, `Sink`, `Interest`, `SinkLayer`, `attach`, `spawn_in`, `Recorder`, `record_current`, `test::{init, span}` (01 §2–§4) | root `Cargo.toml` (members, default members), `context-telemetry/**` | 01 §8 unit tests (isolation of sibling spans, `spawn_in`, round trip, uninterested callsites not built) | — | GPT 6.2 Sol |
| A2 | Rename to the terms of 04 §2 and 07 A2 | `context-daemon/src/{session→graphs,host}/**`, `context-daemon/{README.md,tests/**}`, `tools/http/context-http/{src/lib.rs,src/state/**,src/mcp/sessions.rs (doc),tests/common/mod.rs}`, `context-api/src/daemon/client/{auth,mod}.rs`, `tools/cli/context-cli/tests/guard.rs`, users | move checks (§2) | — | GPT 6 Luna |
| D1 | Move the generic logging files from `context-trace` (07 D1) | `context-trace/src/logging/**`, `context-trace/Cargo.toml`, `context-telemetry/**` | move checks; `cargo test -p context-trace -p context-search -p context-insert -p context-read` green | A1 | Sonnet 5.5 |
| A3 | Inputs in `context-api`; the daemon splits once and reads no files; resolution phase removed (04 §1) | `context-api/src/{input/**,util/split.rs,lib.rs}`, `tools/{cli/context-cli/src/input.rs,mcp/context-mcp/src/server/files.rs}`, `context-daemon/src/{ops/read*,graphs/run.rs,host/{work_context,admission,execute}.rs,work/**}`, removed tests | 04 §1 | A2 | Sonnet 5.5 |
| B1 | `Reader`, `read_set`, read signals; `read_observed`/`read_traced` removed (02) | `context-read/{Cargo.toml,README.md,src/**,tests/reader_behavior.rs,benches/**}` (the daemon's call in `ops/read.rs` is adapted minimally until C1) | 02 §3 | A1, A3 (same daemon file) | Sonnet 5.5 |
| B2 | `context_search::lookup` (03 §1) | `context-search/src/{lib.rs,lookup.rs,tests/lookup.rs}`, `context-daemon/src/ops/search.rs` | 03 §1 | A2 | GPT 6 Luna |
| B3 | Crates `context-render`, `context-format` (03 §2–§4, T15–T17) | root `Cargo.toml`, `context-render/**`, `context-format/**`, `context-daemon/src/{ascii_graph.rs,base64.rs,ops/{mod,text,info,search,render/**,export}.rs,store/file.rs}`, guard in `tools/cli/context-cli/tests/guard.rs`, READMEs | move checks; guard | A3, B2 | Sonnet 5.5 |
| C1 | Thin `ops`: one `read_set` call, command thread in the request span (`spawn_in`), `request.created`/`request.saving` signals, `ReadJob`, `steps` by `record_current`, no signal parameters, `Graphs` no `Backend`, guard (04 §3, T19, T21) | `context-daemon/src/{ops,graphs}/**`, `host/{execute,read_progress}.rs`, `host/tests/**` (backend), `context-daemon/tests/guard.rs` | guard fails on today's code; read reports and event snapshots unchanged | A3, B1, B3 | Sonnet 5.5 |
| C2 | `RequestProgress` as a sink on the request span; no host mutex on the signal path; `Arc<Models>`; `work::Event::decode`; lock-order assertion (04 §4) | `context-daemon/src/{host,work}/**` | 04 §4 | C1 | GPT 6.2 Sol |
| C3 | Queries during reads: tests and docs (04 §5) | `context-daemon/src/host/tests/concurrent.rs`, `context-read/src/tests/reader.rs`, `context-daemon/src/graphs/mod.rs` (doc) | 04 §5 (they document behaviour; a mutation that holds the graph's write lock for the whole read must fail the first) | C1 | GPT 6 Luna |
| C4 | Pending inputs during a read (Q9): the read's `RequestProgress` keeps the tokens of its finished sequences (from `read.done`); a query on the same graph (`validate`, and `info`/`list` where they report inputs) gets them from the host as pending inputs, so retention treats them as inputs; reports mark them pending | `context-daemon/src/{host,work,graphs,ops}/**`, `context-render/src/info.rs`, `context-api/src/types/**` (additive field), `context-daemon/src/host/tests/concurrent.rs` | the `#[ignore]`d real-line reproducer of C3 passes and is un-ignored; a validate after the read sees the same set as recorded inputs | C3, D3 | Sonnet 5.5 |
| D2 | `TelemetryConfig`, profiles, `load`, `init`, destinations console/trace/measure (01 §5); the moved config loader unified; `init` in every binary; test profile replaces the wrapper for thin-stack crates (legacy crates retain it) | `context-telemetry/src/{config,init,layers}/**`, `tools/{http/context-http,mcp/context-mcp,cli/context-cli}/src/main.rs`, `context-trace/src/logging/tracing_utils/{mod,test_tracing}.rs`, `context-api/src/daemon/paths/**`, `context-telemetry/tests/guard.rs` | profile × environment table; guard: no subscriber builders outside `context-telemetry`, no `max_level_*` | D1 | Sonnet 5.5 |
| D3 | Spans and signals after 01 §7 in `context-daemon`, `context-api` and the binaries (the algorithm crates get theirs in B1, V2, V3); `host` span on every host thread; no `println!` in libraries | files of 07 D3, `context-daemon/tests/telemetry.rs` | 01 §8 coverage test and guards | C2, D2 | Sonnet 5.5 |
| D4 | `measure.sample` signals and the `measure` destination (05 §1, was 4.4) | `context-daemon/src/host/progress.rs`, `context-telemetry/src/layers/**`, `context-api/src/daemon/paths/**` | 05 §1 | D3 | GPT 6 Luna |
| E1 | Client events as signals with a delivery sink on the `host` span; `progress` event from phase changes and timer (05 §2, was 5.1; T32) | `context-api/src/event.rs`, `context-daemon/src/{host,work,graphs}/**`, `packages/context-types` | 05 §2 | D4 | GPT 6.2 Sol |
| E2 | Clients on `ProgressView` (05 §3, was 5.2) | `context-api/src/{progress,display,daemon/connect/reach}/**`, `tools/cli/context-cli/src/progress/**`, `tools/mcp/context-mcp/src/server/progress.rs` | 05 §3 | E1 | Sonnet 5.5 |
| E2b | Per-request progress observer (05 §2; user decision after the E2 review): a subscriber naming a request's stream gets that request's `progress` without registering a tenant (bounded, capped per client, scoped like E1); `watch_request` uses it; the CLI drops the local-daemon tenant registration of E2, and `--server` clients get progress again | `context-daemon/src/host/delivery/**`, `context-api/src/{event,control}/**`, `context-api/src/daemon/client/watch.rs`, `tools/http/context-http/src/ws/**`, `tools/cli/context-cli/src/run/**` | an anonymous request's progress reaches only its subscriber; the CLI on `--server` shows progress; isolation between concurrent requests | V4 | Sonnet 5.5 |
| E3 | Removals (05 §4, was 5.3) | `context-api/src/{progress,event,daemon/control,util}/**`, `context-api/tests/data/`, `context-daemon/**`, users | grep test of the removed names | E2b, V4 | GPT 6 Luna |
| E4 | Docs, live check, status (05 §5, was 5.4) | docs, both plans, INDEX files | — (live check by the coordinator) | E3 | GPT 6 Luna |
| F1 | Slow tests: `deeply_nested_reads_do_not_overflow` (2.7 s), the CLI `backend::tests` binary (22 s): smaller inputs with the same property | `context-daemon/src/graphs/tests/**`, `tools/cli/context-cli/src/backend/tests*` | each still fails when its behaviour is broken (mutation check) | C1 | GPT 6 Luna |
| F2 | Slow tests left over budget after F1 (user decision: speed them up): the context-search exhaustive tests (5.6–11.4 s), the oracle acceptance test (19.6 s), context-read `small_inputs_follow_rule_s_prime` (~7 s): same coverage per unit of time (smaller or sampled inputs, shared fixtures, release-mode-only exhaustive sweep where justified) | `context-search/src/tests/**`, `context-read/src/tests/**`, the acceptance test's crate | each still fails when its behaviour is broken (mutation check); `--ensure-time` green for the touched crates | F1 | GPT 6 Luna |
| T1 | Callsite interest race (E3 gate finding): a rebuild that read no attached sink can overwrite a newer one, so an attached sink misses events | `context-telemetry/src/layer.rs` | a stress test of concurrent attach/detach and dispatcher/callsite registration; reader bench within budget | E3 | GPT 6.2 Sol |
| V1 | trace/v1 writer (trace layer, request-trace sink), request traces per profile, retention, parser and log commands on trace/v1, `TraceRecord` TS type (08 §2, §4) | `context-telemetry/src/layers/**`, `context-daemon/src/logs/**`, `context-daemon/src/host/execute.rs` (attach), `context-api/src/types/logs.rs`, `packages/context-types` | 08 §5 | D3 (shares `host/execute.rs`) | Sonnet 5.5 |
| V2 | `graph.*` signals at the edit helpers and the stage commit; `replay` (test-api); completeness test (08 §3) | `context-trace/src/{signals.rs,positioned/**}`, `context-read/src/stage/**`, `context-read/tests/trace_replay.rs` | completeness test fails with any `graph.*` emission removed | B1, D1 | GPT 6.2 Sol |
| V3 | `read.expand`, `search.*`, `insert.*` signals; viewer coverage test (08 §3) | `context-read/src/{expand,forward}.rs`, `context-search/src/{signals.rs,search/**}`, `context-insert/src/{signals.rs,insert/**}` | every signal group present in one read; span nesting | V2, B2 | Sonnet 5.5 |
| V4 | `trace` subscription topic and `Event::Trace`; TS export of all signals (08 §4) | `context-api/src/{event,control}/**`, `context-daemon/src/host/**`, `tools/http/context-http/src/routes/**`, `packages/context-types` | live records equal the request trace file | V1, E1 | Sonnet 5.5 |

Parallel groups (disjoint files): A1 ∥ A2; D1 ∥ A3 ∥ B2; C1 ∥ V2; C2 ∥ C3 ∥ F1; D3 ∥ V3.
B1 waits for A3 (both edit `ops/read.rs`), V1 for D3 (both edit
`host/execute.rs`); V4 runs after E2, before E3.
All other steps are sequential in the order of the table.

## 2. Verification

- **Gate per step:** `cargo test -p context-api -p context-daemon -p
  context-cli -p context-mcp -p context-http` plus `-p` of every other
  crate the step touches (`context-telemetry`, `context-read`,
  `context-search`, `context-render`, `context-format`, `context-trace`),
  and `cargo build --all-targets`. Never `--workspace`.
- **Time budget:** `RUST_TEST_TIME_UNIT=500,2000
  RUST_TEST_TIME_INTEGRATION=2000,5000 cargo test -p <crate> -- -Z
  unstable-options --ensure-time` for the touched crates; after F1 no
  exception remains.
- **Moves (A2, B3, D1):** test names equal modulo the path; moved lines
  equal as a multiset of trimmed lines (ignoring `use`/`mod` lines and
  visibility); no assertion changes; otherwise split the step.
- **Behaviour steps:** every new test fails on the code before the step
  (agent reports the mutation or the parent commit it ran on).
- **Rules:** files ≤ 500 lines including tests; vertical formatting (one
  item per line in nested `use`, one parameter per line in multi-parameter
  signatures); never `cargo fmt`; one implementation per concern (README
  §7).
- **Reviews:** a code-review agent after every step; a security review
  after A3 (file access moves to `context_api::input::resolve_files`) and
  E1 (events to tenants). Findings are fixed with a regression test.
- **Live checks:** after C2 (a large read with concurrent `search` and
  `status` from a second client; status estimates stay responsive) and
  at E4 (redesign 03 §3, "after 5.2").

## 3. Delegation

- One background agent per step on the model of §1, started only when the
  steps it follows are accepted. Parallel groups start together.
- **Prompt:** the step row, the plan section it names, README §3 and §7,
  the gate and time-budget commands, the rules of §2, and the stop
  condition: "gate green, step tests fail without the change, one commit
  with only your paths (`git add <paths>`) and the Copilot co-author
  trailer, nothing pushed; report commit, tests added, mutation results,
  test counts and timings". Agents do not start the next step.
- **Coordinator:** reviews each commit, runs the code-review agent (and
  the security review where §2 says so), fixes or delegates findings,
  writes the row in §4, updates repository memories after A2 (names of
  `Session`/`Graphs`) and after C1 (daemon scope), and only then starts
  the next step.

## 4. Results

**Baseline** (2026-12-09, commit `2208d3a`, rustc 1.99.0-nightly
2026-08-05, 16 cores, WSL2):

- Gate fixes before A1: `747c546` (the `context-mcp` dependency guard ran
  `cargo tree` under workspace feature unification and saw `context-http`
  as a root) and `2208d3a` (`lock_holder` could skip a held entry of
  `/proc/locks`; `locked_graphs_name_the_holding_process` failed ~1 in 10
  `context-daemon` lib runs, 0 in 40 after).
- `cargo build --all-targets` green; gate (`-p context-api -p
  context-daemon -p context-cli -p context-mcp -p context-http -p
  context-read -p context-search -p context-insert -p context-trace`):
  44 test binaries, 758 passed, 0 failed, 11 ignored, 58 s wall.
- Time budget exceeded before any step (not caused by a step):
  `context-search` `tests::exhaustive::{composite_queries_equal_atom_queries
  11.2 s, atom_queries_match_brute_force 6.6 s, queue_pop_order_is_pinned
  5.6 s}`, `context-read` `tests::steps::small_inputs_follow_rule_s_prime`
  6.3 s; at the limit: `context-cli`
  `backend::tests::observed_remote_requests_get_fresh_ids` 1.98 s (F1).
  `deeply_nested_reads_do_not_overflow` now 1.0 s.
- `oracle_speedup` (reader, default budget): `periodic/abc^n_x/128`
  7.63 ms, `random/k4/1024` 69.0 ms, `multi/k4_len64/64` 155.6 ms; full
  table in `target/bench-results/oracle_speedup-baseline.csv` (local).

| Step | Commits | Reviews and timings |
|------|---------|---------------------|
| A2 | `d5928a7` (GPT 6 Luna; doc wording of `auth.rs`/`GraphAccess::closer` fixed after review); before it `80c1e9e` (flaky `context-http` MCP auth test: waited for the socket file, not for `listen`) | review: pure rename, no behaviour change; per-crate test counts equal (api 63, daemon 211, cli 82, mcp 36, http 91); gate 758 passed / 11 ignored, 59 s |
| A1 | `e79f2c5` (GPT 6.2 Sol) | review: (1) `SinkLayer::enabled` vetoed events for all other layers → sink admission is now a per-layer `Filter` (interest cache rebuilt when attachments go 0↔1); (2) explicit-`parent:` events missed sinks outside the emitting thread's scope → routed in `on_event`; both with regression tests failing on the first version; 11 tests in 0.5 s; gate 769 passed / 11 ignored, 66 s |
| B2 | `8e45560` (GPT 6 Luna) | review (coordinator): faithful move of `find`/classification, `Partial::matched` computed in `lookup`; daemon test `outcomes` moved to `context-search/src/tests/lookup.rs`; mutation (partial classification) fails the test; gate 769 passed / 11 ignored |
| A3 | `7e688e3` (Sonnet 5.5) | security review: no findings (path checks of `resolve_files` equal the old MCP ones; the daemon reads no files; `allow_fs` still guards graph paths); code review: MCP read failures below the root had become `InvalidInput` → `read_text` returns `Io` again (test `unreadable_files_below_the_root_are_io_errors`); intended: daemon `Input::File` → `InvalidInput` (was `Forbidden`); gate 764 passed / 11 ignored (resolution tests deleted, 15 added) |
| B1 | `e168faa` (Sonnet 5.5) | review: a panicking read left the daemon request blocked forever (the outer `Sender` kept the step channel open) → the reader thread owns the sender (checked by an injected panic: hang before, panic propagated after; the bridge is temporary until C1); Q3: no divergence (given, reversed, rotated orders match the oracle); `ReadDone.token` uses `-1` for none until `context-telemetry` supports optional fields (V2); bench `periodic` reader 5–10 % faster than the baseline; gate 768 passed / 11 ignored |
| D1 | `8fd440a`, `032f70d` (Sonnet 5.5) | review: pure move (format strings, variables, panic hook unchanged; all macros and items re-exported at the old paths `// until E3`); `path.rs` moved too (only `std`, needed by the config loader); rebase conflict in `context-daemon/Cargo.toml` (dependency added by B1 and D1) fixed; gate 768 passed / 11 ignored, `ngrams` and legacy crates build. Separately found: intermittent hang (~1–3 % of runs) of the `context-http` `mcp_http` binary, pre-existing; investigated in `fix/mcp-hang` |
| — | `848df17` (GPT 6.2 Sol) | intermittent `mcp_http` hang (~1–3 % of runs): hyper reused an HTTP/1 connection while an unread response was held; the next request never reached the server. The raw MCP test client uses no idle pool; 300/300 runs without a hang |
| B3 | `8dcbb37` (Sonnet 5.5) | review: pure move (output, `.ctx` format, errors unchanged; 193 tests before and after); deviations: `search_result` takes the query text, `read_meta` body moved to `native::read_meta_from`, render test helper behind `context-render/test-api` |
| V2 | `c2080c6` (GPT 6.2 Sol) | `graph.child` carries both spaces, link/unlink and overlay; empty `graph.commit` closes a stage; replay reproduces all 94 fixtures; each emission site deleted alone fails the test; optional signal fields (`ReadDone.token: Option<usize>`); reader bench within 5 %; gate 770 passed / 11 ignored |
| D2 | `a73cc42` (Sonnet 5.5) | review: (1) `CONTEXT_PROFILE=test` put console lines on stdout (MCP JSON-RPC corrupted) → test writer on stderr, `test` profile ignored unless the caller asks for it, test `stdout_clean.rs`; (2) `RUST_LOG` overrode the telemetry file → now a fallback below file and `CONTEXT_LOG`; (3) an attached debug `serve` pruned the running daemon's trace files → per-process prefixes, attached `serve` writes no process trace; open: `CONTEXT_*` not forwarded to a spawned daemon (`SPAWN_ENV`, only `RUST_LOG`); gate 787 passed / 11 ignored, suite time unchanged |
| C1 | `b260ef3` (Sonnet 5.5) | review: no findings (per-request span isolation, no lock inversion, event order and read reports unchanged; `read_at` now taken after the whole set); B1's thread bridge removed; temporary `HostSink` on the request span (host lock until C2); `Host` panics without `SinkLayer` (T24), test harnesses use `test::init`; flaky dropped `read.*` events (callsite interest cached before a test subscriber existed) fixed by installing the test dispatcher in `cfg(test)` constructors, 15/15 lib runs; guard fails on pre-C1 code; gate 791 passed / 11 ignored |
| V3 | `b16193c` (Sonnet 5.5) | review: `search.compare.query_pos` was the query leaf's end (now its start, test `compare_signals_carry_leaf_starts`); the read-side `lookup` span recorded `tokens` (now `chars` like `context_search::lookup`, coverage test checks the field); signals carry `*_space` for stage/committed slots; `insert.join.children` is a count; coverage test fails per removed group; reader bench within 5 %; slow tests unchanged; gate 794 passed / 11 ignored |
| C2 | `b7cbde4` (GPT 6.2 Sol) | review: no findings (host → request lock order everywhere, waiters still woken by admission changes, training serialized under the host lock); `signals_do_not_take_the_host_lock` and the three other tests fail under their mutations; live search/status answered within 6 ms during a read; daemon lib 15/15; gate 798 passed |
| F1 | `e2687e8` (GPT 6 Luna) | inline overflow from a run of 3 (test uses 11): 1.7 s → 0.002 s; CLI `observed_remote_requests_get_fresh_ids` 2.5 s → 0.6 s, `a_large_read_is_one_request` 0.59 s → 0.42 s; both mutations fail; `--ensure-time` green for `context-daemon` and `context-cli` |
| C3 | `d6b5ead` (GPT 6 Luna) | finding: during a multi-sequence read a committed sequence root is not yet an input in `GraphMeta.inputs` (published after the whole `read_set`), so `validate` reports a G6 retention violation until the read ends (also single-threaded at each `read.done`); searches are unaffected. Passing test reads atom lines; real-line reproducer `#[ignore]`d. Gate 800 passed / 12 ignored |
| D3 | `e304ae0` (Claude Sonnet 5.5) | review fixes: request spans keep the caller's span as parent (`host` field + `follows_from` instead of forcing the host span); host signals are emitted in the host span and `WorkTransition` carries `request`, deferred transitions flushed in the request span; println guard parses brace depth instead of cutting at `#[cfg(test)] mod tests;`. The C3 reproducer cannot serve as D3's test (it calls `Host::execute` inside a sink; moved to C4). Gate 806 passed / 12 ignored |
| D4 | `1738d23d` (GPT 6 Luna) | review: no findings (fields per 05 §1, emitted after a successful finish and on idle save outside host and request locks, per-layer target filter, debug + `Dev` only and off for an attached `serve`, file from `DaemonPaths` opened `0600` and not pruned); suppressing the finish emission fails the new test. Gate 807 passed / 12 ignored |
| C4 | `e1304e86` (Claude Sonnet 5.5) | pending inputs: `RequestProgress` keeps finished roots from `read.done`; queries (`validate`, `inputs`, `info`, `list`) take graph guard → pending (from the host, host → request order) → meta, additive fields `pending_inputs`/`pending`. Review 1: pending was taken before the graph guard and meta before the guard (fixed, graphs-level order tests fail when reverted). Review 2: commit → `read.done` window inside context-read; `read.done` is now emitted under the commit's write lock (`StageHandle::commit_with`), so `read.done` sinks must not block. The C3 reproducer is un-ignored, asserts validity on every iteration, 60/60 runs. Gate 812 passed / 11 ignored |
| V1 | `748eac26` (Claude Sonnet 5.5) | one `Encoder` for the trace layer, test dump and request sink; `RequestTrace` sink (header, own `span_new`, records, footer with `records`/`groups` counts instead of a separate index; span ids renumbered from 1); request traces on in `Test`/`Dev`; retention at creation 200 files / 1 GiB per graph; log commands on trace/v1 (`analyze_log` gives a flat span list with `depth`, serde_json depth limit); review: a last line cut inside a multi-byte character failed the whole file (fixed: byte lines + `from_slice`, test). Old-format log tests replaced (daemon lib 146 → 120 + 11 new; name and symlink confinement still tested). Rebase conflict with C4 in `host/request.rs` resolved by the coordinator. Gate 790 passed / 11 ignored |
| E1 | `c3a00e0d` (GPT 6.2 Sol) | host delivery sink maps typed signals to protocol events; `progress` from phase changes and a 1 s timer, published outside the host lock; request/tenant scoping, graph events by exact graph identity; bounded channels drop and report lag; legacy `read.done` delivery deferred until the graph write lock is released (C4). Review: (1) out-of-order progress (revision check and send not serialized between timer and request thread) → per-request `Route::send_progress` lock; (2) clean `close(save=true)` published a phantom `saving` phase → no Save phase entered. Security review: no vulnerabilities; noted one thread per event channel without a cap → user decision: per-tenant cap of 16 channels (1008 policy close). Re-review clean. Load/save bytes stay 0 while active (no partial I/O counters in the format layer) |
| S1 | `0dcdd9f9`, `82b2052b` (Sonnet 5.5) | user decisions after the E1 security review: WebSocket `subscribe` requires the Query permission (`forbidden` otherwise, test); `SPAWN_ENV` forwards `CONTEXT_LOG`/`TRACE`/`CAPTURE`/`PROFILE`/`TELEMETRY` to a spawned daemon, `CONTEXT_TOKEN` and client settings excluded (closes the D2 open point). Gate 792 passed / 11 ignored |
| F2 | `6c585289` (GPT 6 Luna) | search atom queries 12.2 → 0.8 s, composite 18.1 → 0.9 s, queue order 9.7 → 0.7 s (stratified samples, full sweeps `#[ignore]`d), read Rule S′ 7.5 → 0.3 s, oracle acceptance 4.8 → 0.05 s, search acceptance 9.3 → 0.3 s (shared fixtures), insert gate 2.4 → 1.0 s; every changed test fails under its mutation; `--ensure-time` green. Gate (with E1) 804 passed / 15 ignored, test run 48 s |
| E2 | `2587bfae` (Claude Sonnet 5.5) | `ProgressView` (last `progress` event + receive time, client-side countdown floored at 0), `display::progress_text`; CLI ticker (terminal) and line mode (only `starting`/`blocked`, keeps scripts' stderr quiet; "as built" in 05 §3); MCP one notification per event (`progress` = elapsed, monotonic). Review: a mutating CLI command on `--server` registered a tenant and lost the `--token` hint → `--server` stays `OneShot`, hello errors carry the hint, test; MCP A/B isolation check restored. Accepted: fixed 5 s `starting` seed in `connect` (D14), a final `progress` may arrive after the HTTP response (two connections). Open → E2b: unregistered clients get no progress. Gate 807 passed / 15 ignored |
| V4 | `207fc5ac` (Claude Sonnet 5.5) | `trace` topic (store socket only + Query; not in "all topics"; `names` filter), one `Event::Trace` per record from the request's `span_new` to `span_close` with the same `Encoder` as the file (header/footer not sent live); TS export of all 35 signals with a completeness test (`cargo test -p context-daemon --features ts-gen ts_signals`). Review: (1) the trace queue drained into the shared 1024-slot context-http broadcast (bursts lagged trace and other subscribers, trace `Lagged` reached all connections) → `HostConfig::trace_events`, own broadcast sized by `trace_queue` (8192), per-socket forwarder only while subscribed; (2) concurrent streams indistinguishable (span ids from 1, wire ids client-chosen or absent) → host-unique `trace` stream id in `Event::Trace` and in the file header, `request` filter removed. Re-review clean. Gate 814 passed / 15 ignored |
| E2b | `4fd44965` (Claude Sonnet 5.5) | per-request observer: client-generated 128-bit `ObserveToken` (16–64 chars, taken tokens refused) sent with the request (`X-Context-Observe`, WS `observe_token`) and subscribed with WS `observe`/`unobserve`; Query permission, public listeners allowed (only the caller's own requests); delivered under E1's per-request lock instead of the tenant channel; CLI back to `OneShot`, `--server` shows progress. Security review: no vulnerabilities. Code review: (1) an ended request kept its connection slot (17th sequential observe failed) → observers end with the request and the connection prunes them; (2) a thread per observer without a global cap → no thread (non-blocking sink into the connection's queue), host-wide cap 1024. Gate 828 passed / 15 ignored |
| F2b | `225b6c6e` (GPT 6 Luna) | context-mcp daemon progress tests 6.2–7.0 s → 1.9–2.2 s (reads 5k → 2k chars, still ≥ 2 progress events, A/B isolation kept), server-side queued read 5.2 → 2.4 s; all nine changed tests fail under their mutations. Three context-cli unit tests stay at 0.45–0.72 s (over the 500 ms unit warning, under the 2 s limit; external-server coverage). Gate 828 passed / 15 ignored, 54 s |
| E3 | `ac6ae6a2` (GPT 6 Luna) | removed: read plan and `ProgressTracker`/`plan_read`/`estimate`, `ReadProgress`/`Wait`/`WaitEnd` events and topics, the daemon's legacy tee (`LegacyEvent`, `read_progress.rs`), the end offset of `split_each`, old `LOG_*`/`TRACING_CONFIG` support, obsolete fixture and TS types; guard test fails if any of the 18 removed names reappears (plans excluded). Kept: `WaitReason`, `split_each`, `GraphMeta`, wait signals; `KEEP_SUCCESS_LOGS` deprecated alias. Review: (1) WS subscriptions naming removed topics were rejected (lost `graph_changed` too) → lenient subscribe: unknown topics dropped, `wait` → `graph_busy`, reply lists accepted topics; (2) lost `WaitReason::Unknown` fallback test → restored on `progress`. Tests 828 → 798 (legacy tests retired). Gate 797 passed / 1 failed / 15 ignored: `context-search` `compare_signals_carry_leaf_starts` captured no signals once (0/20 on rerun) → callsite interest race in `context-telemetry`, step T1 |
| E4 | `9de1e81b` (GPT 6 Luna) + coordinator | docs: READMEs (root, context-api, context-daemon, context-telemetry, CLI, HTTP, MCP), `04_CLIENT_SHELL.md`, `05_MCP.md`, plan status and INDEX files. Live check (debug binaries, temp store, `script` terminals): a 4k-char read shows `reading in4000.txt · 1.3k of 4.0k chars · 7s left` counting down; a second client's read shows `blocked on g: write by an anonymous client · 1 ahead · 11s left` counting down every second, then `reading`; `loading`/`saving` and a third request blocked on `loading` were not observable (86 KB graph loads and saves instantly; covered by tests). Findings: (1) for superlinear reads the remaining time reaches 0 at ~3.1k of 4.0k chars and the "left" part disappears for the rest (estimate not corrected from the observed rate); (2) a blocked countdown jumped once from 4 s back to 5 s on a new estimate; (3) debug reads grow superlinearly (1k chars 3.2 s, 2k 8.2 s, 4k 21 s; 30k did not finish in 5 min), and the daemon does not stop on SIGTERM during a read |
