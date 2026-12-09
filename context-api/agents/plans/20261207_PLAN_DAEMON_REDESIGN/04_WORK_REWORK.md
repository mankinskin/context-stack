# 04 — Rework of step 4.2 (cost models) before it is accepted

**Date:** 2026-12-09 · **Status:** 📝 planned · **Replaces:** the open
"complete calibration" item of 4.2 (03 §5) · **Changes:** 4.3 is extended
by R7 (one estimator).

## 1. Why

The uncommitted 4.2 work passes the gate (467 passed, 1 ignored; daemon
unit tests 3.8 s), but its review on 2026-12-09 found structure problems,
not estimation problems. Exact estimates are **not** a goal: a rough,
finite, decreasing estimate is enough (README §1.4). The goal is a clear,
functional-style implementation and fast tests.

| # | Finding | Where |
|---|---------|-------|
| F1 | Two estimators run side by side: `Rates`/`Cost`/`ProgressTracker` and `Models`/`WorkTracker`; saves are recorded into both. | `host/{cost,state,admission,guards}.rs` |
| F2 | Training is not uniform: loads train the shared model directly, also when the request later fails; everything else trains on success only. | `host/execute.rs` (`ensure_loaded`), `host/guards.rs` |
| F3 | `WorkTracker` has 15 mutable fields; `remaining()` is one ~70-line branch with magic numbers and an `unwrap()`; phases are found by searching the first phase of a type (ambiguous for `Running`); `signal` has an unused `_models` parameter. | `work/tracker.rs` |
| F4 | `lock().graphs.get_mut(..).and_then(run_mut(run))` + tracker call repeated ~8×. | `host/{execute,leases}.rs` |
| F5 | Duplicated logic: the "needs a loaded graph" command list, curve bounds, `ReadInputSize` units; `defaults::parameters` returns an unnamed `(c, p, prior)` tuple. | `host/execute.rs`, `work/{model,defaults}.rs` |
| F6 | Resolution progress is woven into splitting: every item is copied through `ResolutionProgress::copy` to count bytes; file progress is `(read + copied) / 2`. | `ops/read.rs`, `ops/read/resolution.rs` |
| F7 | Formatting churn: host files reformatted (imports and signatures collapsed) against the committed vertical style. | `host/*.rs` |
| F8 | Tests pin calibration accuracy (×2.1, ×3, ≤ 82 % on a recorded trace); defaults carry six significant digits and a long measurement write-up. | `work/{defaults,tests}.rs`, 03 §5 |
| F9 | Layout: `host/list.rs` keeps tests inline; `work/tests.rs` is at 500 lines; `models` is keyed by graph path and, for `List`, by the store directory. | `host/list.rs`, `work/tests.rs`, `host/state.rs` |
| F10 | Slow tests (all pre-existing): `concurrent_read` 2 × 19.5 s, `compat::protocol_mismatch…` 18.7 s, `read_text_body` 16.4 s, `ws_pipelining` 15.7 s, `tenants::status_wait_events…` 15 s, `shutdown…` 14.9 s; new: `new_graph_save::file_growth_while_queued…` 1.8 s (real thread and wait). | `tools/{http,cli,mcp}/**/tests`, `context-daemon/src/host/tests/new_graph_save.rs` |

## 2. Target shape (functional core)

```text
Command + WorkContext ──plan()──► Work            (immutable phase list)
Work ─────────────────start()───► Progress        (value: phase index + per-phase state)
(Progress, &Work, Signal, now) ──apply()──► (Progress, Vec<Sample>)
(&Work, &Progress, &Models, now) ──remaining()──► Duration
Models + successful request's samples ──train()──► Models   (one place: request end)
```

- `Work` is built once at admission; reconciliation (stale load snapshot,
  read-create) returns a new `Work` and never searches by `Phase`.
- `Progress` is a small value per phase kind (`Fixed { started }`,
  `Resolving { done, total, started }`, `Reading { items, current, done,
  checkpoints }`); the phase cursor is an index.
- `apply` and `remaining` are pure functions without `&mut self`; samples
  are data returned by `apply`, applied by the host only when the request
  succeeds. No code path calls `Models::observe` outside `train`.
- One table maps each `Kind` to `Defaults { c, p, bounds, reference }`
  (named fields, rounded to two significant digits).
- The host has one accessor for a running request's tracker.

## 3. Steps

Order: R0 → R1 → R2 → R3 → (R4 ∥ R5) → R6 → R8 → accept 4.2 → R7 (= 4.3).
R9 is independent and may run at any time (disjoint files).

| Step | Change | Files | Verification (new tests fail without the change) | Model |
|------|--------|-------|---------------------------------------------------|-------|
| R0 | Commit the current 4.2 state as a WIP baseline so every rework step is a reviewable diff. No code change. | — | gate green; `git status` clean | — (direct) |
| R1 | Revert formatting churn (F7): restore the committed vertical import/signature style in every touched host file; no other change. | `context-daemon/src/host/*.rs`, `session/run.rs` | test names before/after equal; the multiset of trimmed non-`use` lines is unchanged; `git diff HEAD~1 -- host` contains no hunk that only reflows code | GPT 6.2 Luna |
| R2 | Shared helpers (F4, F5, F9): `Inner::with_running(key, run, f)`; one `fn needs_loaded_graph(&Command)` used by host and `Work`; `Defaults` struct with bounds; `ReadInputSize::units()`; move `list.rs` tests to `host/tests/list.rs`; split `work/tests.rs` by concern. | `host/{execute,leases,list,work_context}.rs`, `host/tests/**`, `work/{model,defaults,curve}.rs`, `work/tests/**` | behaviour unchanged: test names equal (modulo moves), no assertion changed; grep: `run_mut(run)` appears only in the helper; the command list appears once; every `.rs` file ≤ 500 lines | GPT 6.2 Luna |
| R3 | Functional core (F3, §2): `Work`/`Progress`/`apply`/`remaining`/`train`; reconciliation returns a new `Work`; phase cursor by index; no unused parameters, no `unwrap`, named constants. Start with a short design note in the PR description reviewed by a rubber-duck agent before coding. | `context-daemon/src/work/**`, call sites in `host/**` | existing behaviour tests pass; new tests: `remaining` is non-increasing in `now` without signals; `apply` of a progress signal never increases `remaining`; two `Running` phases (`ReadCreate` + `Read`) advance by index, not by type; `remaining` and `apply` take no `&mut`; `rg 'fn .*&mut self' work/` finds only `Models::train` | GPT 6.2 Sol |
| R4 | Uniform training (F2): loads and saves become samples of the request (from `apply`/host phase ends) and are trained only in `guards::finish` on success (`List` in `execute_list` and idle saves in `lifecycle::reap` stay separate success-gated endpoints, all through `Models::train`); `models` keyed by an explicit `ModelKey { Graph(path), Store }`. | `host/{execute,guards,list,state}.rs` | a cold load followed by a failing command leaves the `Load` sample count unchanged (fails today); `rg 'observe\(' context-daemon/src` hits only `work/` | Claude Sonnet 5.5 |
| R5 | Resolution progress without copying (F6): `split_each` reports byte offsets; progress is derived from offsets and file bytes read; items are built once without a progress-aware copy; drop the `(read + copied) / 2` heuristic (file reading and splitting are two sub-amounts of one total). | `ops/read.rs`, `ops/read/resolution.rs`, `ops/read/resolution_tests.rs` | existing resolution tests pass (amounts may change, monotonicity must hold); new: items are identical with and without a signal sink; progress `done` is monotone and ends at `total` | Claude Sonnet 5.5 |
| R6 | Behaviour tests instead of calibration tests (F8): remove `measured_bootstraps_are_in_scale…`, `provisional_byte_models_avoid_orders…`, the 0.82 bound of `read_trace_has_bounded_online_remaining_error` (keep the trace as a smoke test: finite, non-negative, ≈ 0 at the end); add: every kind's default is finite and > 0 for size > 0; training moves the prediction towards the sample; failed requests never train. Round defaults to two significant digits. | `work/{defaults,tests/**}.rs`, `context-api/tests/data/read_trace_1m.csv` (kept or removed) | each new test fails against a deliberately broken implementation (e.g. `train` ignoring samples); no test asserts a numeric accuracy bound | GPT 6.2 Luna |
| R8 | Docs: replace the 4.2 measurement write-up in 03 §5 with a short paragraph (method, "rough bootstrap, not a calibration"); 02 §4 describes §2's shape; 4.2 results row; INDEX status. | `02_PROGRESS.md`, `03_STEPS.md`, `../INDEX.md` | — | GPT 6.2 Luna |
| R7 | = step 4.3, extended (F1): blocked, close and lease estimates come from the running requests' trackers and `Models`; remove `Rates`, `Cost`, `Running::tracker` and the `ProgressTracker` use in the daemon (`Access` stays; the `context-api` types are removed in 5.3). | `host/{cost,state,admission,execute,guards,leases,status}.rs` | 4.3's tests (finite estimate behind a write and a search; behind a load = the load's remaining time); `rg 'Rates\|Cost::\|ProgressTracker' context-daemon/src` is empty | GPT 6.2 Sol |
| R9 | Fast tests (F10): replace real sleeps/polling with the test clock, event waits or smaller inputs; keep each test's intent. One sub-task per slow file. | `context-daemon/src/host/tests/new_graph_save.rs`, `tools/http/context-http/tests/{concurrent_read,read_text_body,ws_pipelining}.rs`, `tools/cli/context-cli/tests/daemon/compat.rs`, the `tenants`/`shutdown` modules of `tools/http/context-http/tests/lock_and_discovery` | time budget below (§4) holds; test count unchanged; each rewritten test still fails when its feature is broken (checked once by a temporary mutation, noted in §6) | Claude Sonnet 5.5 (per file) |

Every step keeps the structure rule (files ≤ 500 lines including tests,
folders per concern, one implementation of shared logic) and the
committed vertical formatting.

## 4. Verification

- **Gate per step** (03 §3): `cargo test -p context-api -p context-daemon
  -p context-cli -p context-mcp -p context-http` and `cargo build
  --all-targets`; never `--workspace`.
- **Time budget** (libtest, nightly, verified 2026-12-09):

  ```sh
  RUST_TEST_TIME_UNIT=500,2000 RUST_TEST_TIME_INTEGRATION=2000,5000 \
  cargo test -p context-daemon --lib -- -Z unstable-options --ensure-time
  ```

  Unit tests: warn > 0.5 s, fail > 2 s; integration tests: warn > 2 s,
  fail > 5 s. New and rewritten tests (R3–R6, R9) must pass it. Known
  offender outside this plan: `session::tests::deeply_nested_reads_do_not_overflow`
  (2.9 s) — note, not fix. Use `--report-time` to record timings in §6.
- **Refactor steps (R1, R2):** test names before/after equal; no
  assertion changed; trimmed-line multiset compare for moves.
- **Functional core (R3):** the rubber-duck review of the design note
  happens before coding; the code review afterwards checks §2 point by
  point.
- **Each step:** a code-review agent on the step's diff; every finding is
  fixed with a regression test that fails without the fix. No security
  review needed (no new inputs, transports or permissions).

## 5. Delegation

- **Models:** GPT 6.2 Sol for design-heavy, cross-cutting steps (R3, R7);
  Claude Sonnet 5.5 for bounded behaviour changes with tests (R4, R5, R9);
  GPT 6.2 Luna for mechanical, behaviour-preserving work (R1, R2, R6, R8).
- **Parallelism:** one background agent per step. R4 (host) and R5
  (`ops/read`) have disjoint files and run in parallel after R3. R9 runs in
  parallel with everything; its sub-tasks touch disjoint test files and may
  run as separate agents. All other steps are sequential (shared
  `work/**` and `host/**`).
- **Prompt for each agent:** this file's step row and §2, the finding(s)
  it fixes, the gate and time-budget commands, the rules (≤ 500 lines,
  vertical formatting, no `--workspace`, no new estimation accuracy
  assertions, tests fail without the change), and the stop condition:
  "gate green, step verification met, one commit with the Copilot
  co-author trailer, nothing pushed; report commits, test counts and
  timings". Agents do not start the next step.
- **Between steps:** the coordinator reviews the result, runs the
  code-review agent, writes the row in §6, and only then starts the next
  agent.

## 6. Results

| Step | Commits | Reviews and timings |
|------|---------|---------------------|
| R0 | 616261a (4.2 baseline), a4cc5bb (plan) | gate 467 passed, 1 ignored |
| R1 | 5fd81e4 | formatting only; diff vs d4004a1 in touched files 845+/340− → 698+/61−; test names equal (163); gate 467 passed, 1 ignored |
| R2 | 452942e | `with_running`, `needs_loaded_graph`, `Defaults`, `ReadInputSize::units`; tests moved to `host/tests/list.rs`, `work/tests/`; 161 test names equal; max file 471 lines; gate 467 passed, 1 ignored |
| R3 | — | design note reviewed (rubber-duck: proceed with changes). Decisions: estimates never rise with time or progress credit at fixed assumptions (rise only on new evidence); drop request-local calibration, checkpoint fitting and best-rate resolve heuristics; transition table with fake-time tests; plan replacement only while progress is untouched; `Finish` terminal |
| R3 (impl) | f539b52 | `work/transition.rs` (pure `start`/`apply`/`remaining`, transition table), `work/reading.rs`, host adapter `host/work_tracker.rs`; read-trace test reduced to a smoke check (part of R6). Code review: one Medium finding — Save planned from the static save mode while the session's mode can change at runtime → fixed in R4 with a regression test. Gate 475 passed, 1 ignored |
| R4 | de1a9ea | all request samples (incl. the loader's Load) buffered and trained in `guards::finish` on success; `List` and idle saves separate success-gated endpoints; `ModelKey { Graph, Store }`; Save planned from `Session::saves_on_write`. Code review: no findings; `failed_request_after_cold_load_does_not_train_the_load` and the runtime save-mode test verified to fail on f539b52 |
| R5 | eb2d19e | `split_each` (context-api) reports item end offsets; progress = offsets (+ bytes read for files, total 2 × size); no progress-aware copy. Code review: no findings (CRLF, multibyte, empty items checked) |
| R6 | 70f2b77 | holdout accuracy tests removed; synthetic read trace (CSV kept, still used by `context-api`); defaults rounded to two significant digits; new: every default positive/zero-at-zero, training moves predictions towards samples (fails when `Models::train` ignores samples). Agent interrupted by a codespace restart; finished directly |
| R9 | 610dafc, 1a8182c, f11776e, b47f87b, 1d9c547 | cause: oversized read inputs (`corpus(6000)`/24 KB → 1500). `concurrent_read` 2×18.8 s → ~1 s; `read_text_body` 15 s → 0.5 s; `ws_pipelining` 14.8 s → 0.65 s; `tenants` 15 s → 1.0 s; `shutdown` 14.9 s → 1.0 s; `lock_and_discovery` binary 41 tests in ~2 s. Behaviour mutation checks fail each test (`read_text_body` only checked by an assertion mutation). CLI `compat` already ~2 s (the 18.7 s was the harness's one-time `context-http` rebuild); no change. `new_graph_save` 1.8 s → 0.012 s (one 200-char `x` item was a slow reader workload; same bytes split into lines; fails when `Resolved` stops revising the save size). Gate after R6/R9: 480 passed, 1 ignored, 1 min 55 s wall (was 3 min 12 s). Note: after the restart a stale `context-trace` artifact built in another checkout (`/workspaces/cs-old`) failed `export_import_v3`; touching `context-trace/src/positioned/interchange/fixtures.rs` rebuilt it |
| R8 | b17e0d6, a9234e6 | 03 §5 bootstrap write-up shortened to one paragraph ("rough bootstrap, not a calibration"); 02 §4 describes `Work`/`Progress`/`apply`/`remaining` and success-only training; 4.2 accepted; INDEX status. Coordinator review: the rewrite had dropped the 4.3 and 4.4 specs from 02 §4 → restored (a9234e6) |
| R7 | 0f7fb75, 8132a8d | one estimator: `Rates`, `Cost`, `Running::tracker` and the daemon's `ProgressTracker` use removed (`Access` moved to `host/access.rs`); writer waits = writer's `remaining` + queued work estimates; lease = the holder's slowest running request, else expiry; close = its tracker, or the drain + its work; load = `loading_remaining`; idle unloads get a tracker. Tests: fake-time estimates behind a write and a search and behind a load (mutations fail them). Code review: one Medium finding — an exclusive ticket behind a writer ignored its own drain, so the estimate rose later without new evidence → fixed (8132a8d), test expects the drain. `rg 'Rates\|Cost::\|ProgressTracker' context-daemon/src` empty. Gate 482 passed, 1 ignored; only `deeply_nested_reads_do_not_overflow` (2.7 s) exceeds the time budget |
