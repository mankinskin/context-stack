# Plan: Repository Structure Reorganization (`context-stack`)

- **Date:** 2026-12-11
- **Status:** ✅ Done (2026-12-11)
- **Scope:** Workspace-wide (`context-stack` root, all workspace crates, `tools/`, `packages/`, `README.md`, and extraction handoff for `tools/context-editor`)

---

## 1. Goals & Target Layout

Make the repository layout mirror the architecture and dependency direction of
`context-stack`, remove stray/tracked artifacts, decouple the unrelated 3D
editor subproject, flatten `tools/`, and centralize workspace Cargo metadata.

### Target Top-Level Directory Tree

```text
context-stack/
├── .cargo/                  # Workspace Cargo config (feature-unification)
├── .vscode/                 # Shared editor settings
├── .workflow-tools/         # Root specs and tickets
├── .audit/                  # Local audit output placeholder (.gitignore)
├── agents/
│   └── plans/               # Workspace-wide plans + INDEX.md
├── crates/                  # Core algorithm stack (trace < search < insert < read)
│   ├── context-trace/
│   ├── context-trace-macros/
│   ├── context-search/
│   ├── context-insert/
│   └── context-read/
├── runtime/                 # Protocol, telemetry, presentation, codec, daemon
│   ├── context-telemetry/
│   ├── context-api/
│   ├── context-render/
│   ├── context-format/
│   └── context-daemon/
├── legacy/                  # Frozen row-model crates (excluded from default-members)
│   ├── context-trace-legacy/
│   ├── context-search-legacy/
│   ├── context-insert-legacy/
│   └── context-read-legacy/
├── ngrams/                  # N-gram reference/oracle implementation
├── tools/                   # Flat user-facing binaries & release benchmarks
│   ├── context-cli/
│   ├── context-http/
│   ├── context-mcp/
│   └── context-bench/
├── packages/
│   └── context-types/       # Generated TypeScript bindings (with package.json + README.md)
├── research/                # Long-form research archives (e.g. 20261127_HASSE_RESEARCH)
├── Cargo.toml               # Workspace members, default-members, [workspace.dependencies]
├── Cargo.lock
└── README.md                # Accurate Repository Map & commands
```

### Non-Goals
- No behavioral or API changes to any algorithm, protocol, daemon, or CLI/HTTP/MCP command.
- No changes to crate names (Cargo package names remain identical: `context-trace`, `context-api`, `context-bench`, etc.).
- No migration of `context-*-legacy` code or `ngrams` internals beyond path updates.

---

## 2. Path-Sensitive Code & Config Inventory

Every move in Phases 3–4 must update these verified path-sensitive locations:

| File | Current Path Assumption | Required Update |
| --- | --- | --- |
| `Cargo.toml` | Flat root members, `tools/{cli,http,mcp}/context-*`, `tools/bench`, `tools/context-editor/*`, `ticket_workspace = ".ticket"` | Update `members`, `default-members`, `[workspace.metadata.context-stack].members`, remove `tools/context-editor/*`, update `ticket_workspace = ".workflow-tools/ticket"` |
| All crate `Cargo.toml` files | Relative `path = "../..."` or `path = "../../..."` | Update inter-crate `path` entries after moves (or centralize in `[workspace.dependencies]` in Phase 5) |
| `context-telemetry/tests/guard.rs:13` | `Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()` (assumes depth 1) | Walk up to workspace root (or `.parent().unwrap().parent().unwrap()` once under `runtime/context-telemetry`) |
| `context-daemon/src/ts_signals.rs:28,31,37` | `DIR = "../packages/context-types/src/generated/signals"`, `CRATES = ["context-trace", ...]`, `root = manifest.parent()` | Resolve workspace root cleanly (depth 2 under `runtime/context-daemon`), update `DIR` to `"../../packages/context-types/src/generated/signals"`, map signal crates to `crates/context-{trace,search,insert,read}` and `runtime/context-daemon` |
| `context-api/src/lib.rs` (`ts_export!`) | `export_to = "../../packages/context-types/src/generated/"` (relative to `<crate>/bindings/`) | Update to `"../../../packages/context-types/src/generated/"` once under `runtime/context-api` (or configure via `TS_RS_EXPORT_DIR`) |
| `context-trace-legacy/src/graph/{visualization,snapshot,search_path}.rs` | 16 `#[ts(export, export_to = "../../packages/context-types/src/generated/")]` attrs | Update to `"../../../packages/context-types/src/generated/"` once under `legacy/context-trace-legacy` (note: legacy crates are frozen, so keep edits strictly limited to the path prefix) |
| `tools/cli/context-cli/tests/guard.rs:10` | `Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")` (assumes depth 2 inside `tools/`) | Update to `.join("..")` once flattened to `tools/context-cli` (or walk up to `[workspace]`) |
| `tools/bench/src/common.rs:41` | `workspace_root()` uses `.parent().and_then(Path::parent)` (depth 2) | Still depth 2 under `tools/context-bench`; update doc comment from `tools/bench` to `tools/context-bench` |
| `context-trace/src/positioned/interchange/fixtures.rs` | `PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../context-read/tests/fixtures/v3")` | Remains valid because `context-trace` and `context-read` stay siblings under `crates/` |
| `ngrams/src/tests/retention.rs` | `concat!(env!("CARGO_MANIFEST_DIR"), "/../context-read/tests/fixtures/v3/scenarios.json")` | Update to `"/../crates/context-read/tests/fixtures/v3/scenarios.json"` |
| `context-telemetry/src/tracing_utils/path.rs` | Walks up parents until `[workspace]` | Already depth-independent; verify no changes needed |

---

## 3. Phased Execution Plan

Execute phases sequentially so each phase lands as a clean, independently
verifiable commit (or PR) with `git mv` preserving file history.

---

### Phase 1 — Hygiene Cleanup & `.gitignore` Hardening (Low Risk)

Clean up tracked/stray artifacts before moving any directories.

#### Steps
1. **Remove tracked IDE & stray config folders:**
   - `git rm -r context-read/.idea` (contains obsolete `seqraph.iml`).
   - `git rm -r ngrams/.cargo` (contains only commented-out `#debug = true`).
2. **Fix split `ts-rs` bindings:**
   - Remove `context-api/bindings/serde_json/JsonValue.ts` (`git rm -r context-api/bindings`).
   - Verify `ts-rs` export (`cargo test -p context-api -p context-daemon --features context-api/ts-gen,context-daemon/ts-gen --lib export_bindings`) writes cleanly into `packages/context-types/src/generated/` without recreating `context-api/bindings/`.
3. **Remove stale local directories (untracked):**
   - Delete `context-daemon/target/`, `context-read/target/`, and `context-insert/agents/prototypes/__pycache__/`.
4. **Harden `.gitignore`:**
   - Add `.idea/`, `__pycache__/`, `*.pyc`, and `**/bindings/` (if `ts-rs` default output should never be committed).
5. **Review root `.mcp.json`:**
   - Currently hardcodes `/home/codespace/.cargo/bin/context-mcp` and `/workspaces/context-stack`. Either generalize to `context-mcp` on `PATH` with relative `.context-engine` or remove if machine-specific.
6. **Fix `Cargo.toml` ticket metadata:**
   - Update `ticket_workspace = ".ticket"` → `ticket_workspace = ".workflow-tools/ticket"`.

#### Verification
- `git status --ignored` shows no stray `.idea/`, `__pycache__/`, or nested `target/` dirs.
- `cargo test -p context-api -p context-daemon --features context-api/ts-gen,context-daemon/ts-gen --lib export_bindings` passes with clean `git diff packages/context-types`.
- `cargo test` (default members) passes.

---

### Phase 2 — Extract `tools/context-editor` to Separate Repo/Submodule

Decouple the Bevy/Rapier/Dioxus/Blitz/SpacetimeDB 3D editor from `context-stack`
into the dedicated repository `https://github.com/mankinskin/context-editor.git`.

#### Steps
1. **Extract with history into `mankinskin/context-editor`:**
   - From a clean clone/worktree of `context-stack`, split `tools/context-editor` preserving commit history (including `kernel/`, `sandbox-app/`, and its `.workflow-tools/`):
     ```bash
     git subtree split --prefix=tools/context-editor -b context-editor-extract
     ```
   - Clone/checkout `context-editor-extract` into a standalone repo, add a root `Cargo.toml` workspace listing `members = ["kernel", "sandbox-app"]` and `resolver = "2"`, generate its own `Cargo.lock`, and verify `cargo test --workspace`.
   - Push `main` to `https://github.com/mankinskin/context-editor.git`:
     ```bash
     git remote add origin https://github.com/mankinskin/context-editor.git
     git push -u origin main
     ```
2. **Mount in parent `context-engine` superproject** (outside this repo):
   - Add `https://github.com/mankinskin/context-editor.git` as a sibling submodule at `context-editor/` in `context-engine` (following the submodule branch rule: `main` superproject tracks `main` child branches).
   - Update any references in `context-engine` docs/scripts from `context-stack/tools/context-editor` to `context-editor`.
3. **Remove from `context-stack`:**
   - Remove `"tools/context-editor/kernel"` and `"tools/context-editor/sandbox-app"` from `Cargo.toml` (`members` and `[workspace.metadata.context-stack].members`).
   - `git rm -r tools/context-editor`.
   - Run `cargo update --workspace` (or `cargo check`) to prune Bevy/Rapier/Dioxus/Blitz/SpacetimeDB from `context-stack/Cargo.lock`.

#### Verification
- `context-stack/Cargo.lock` shrinks significantly and no longer contains `bevy`, `dioxus`, `wgpu`, or `spacetimedb-sdk`.
- `cargo test` passes in `context-stack`.
- `cargo test -p context-editor-kernel` passes in the new `context-editor` repo.

---

### Phase 3 — Flatten `tools/`

Remove the single-child wrapper folders under `tools/` and align directory names
with Cargo package names.

#### Steps
1. Move with `git mv`:
   - `tools/cli/context-cli` → `tools/context-cli`
   - `tools/http/context-http` → `tools/context-http`
   - `tools/mcp/context-mcp` → `tools/context-mcp`
   - `tools/bench` → `tools/context-bench`
   - Remove empty `tools/cli/`, `tools/http/`, `tools/mcp/`.
2. Update `Cargo.toml` (`members`, `default-members`, `[workspace.metadata.context-stack].members`).
3. Update relative `path = "../../..."` → `path = "../..."` inside `tools/context-{cli,http,mcp}/Cargo.toml` (for `tools/context-bench`, depth is unchanged at `../..`).
4. Update `tools/context-cli/tests/guard.rs` (`join("../..")` → `join("..")`, or walk up to `[workspace]`).
5. Update `tools/context-bench/src/common.rs` doc comment (`tools/bench` → `tools/context-bench`).
6. Update install paths in root `README.md` (`--path tools/context-cli`, `--path tools/context-http`, `--path tools/context-mcp`).

#### Verification
- `cargo test -p context-cli -p context-http -p context-mcp -p context-bench` passes (including `tools/context-cli/tests/guard.rs`).
- `cargo build --all-targets` succeeds.

---

### Phase 4 — Group Workspace Crates by Layer (`crates/`, `runtime/`, `legacy/`)

Group the 14 root `context-*` crates into three clear layer directories while
keeping `ngrams/` at root as the standalone oracle.

#### Steps
1. Create directories and move with `git mv`:
   - **Core stack (`crates/`):**
     - `context-trace` → `crates/context-trace`
     - `context-trace-macros` → `crates/context-trace-macros`
     - `context-search` → `crates/context-search`
     - `context-insert` → `crates/context-insert`
     - `context-read` → `crates/context-read`
   - **Runtime/service layer (`runtime/`):**
     - `context-telemetry` → `runtime/context-telemetry`
     - `context-api` → `runtime/context-api`
     - `context-render` → `runtime/context-render`
     - `context-format` → `runtime/context-format`
     - `context-daemon` → `runtime/context-daemon`
   - **Frozen legacy stack (`legacy/`):**
     - `context-trace-legacy` → `legacy/context-trace-legacy`
     - `context-search-legacy` → `legacy/context-search-legacy`
     - `context-insert-legacy` → `legacy/context-insert-legacy`
     - `context-read-legacy` → `legacy/context-read-legacy`
2. Update root `Cargo.toml` (`members`, `default-members`, `[workspace.metadata.context-stack].members`).
3. Update relative path dependencies in every crate's `Cargo.toml`:
   - Intra-group deps (`crates/*` → `crates/*`, `runtime/*` → `runtime/*`, `legacy/*` → `legacy/*`) stay `../<crate>`.
   - Cross-group deps (`runtime/*` → `crates/*`, `tools/*` → `runtime/*` or `crates/*`, `legacy/*` → `crates/context-trace`) become `../../<group>/<crate>`.
   - `ngrams/Cargo.toml`: `../crates/context-trace` and `../legacy/context-trace-legacy`.
   - `tools/context-bench/Cargo.toml`: `../../runtime/...`, `../../crates/...`, `../../ngrams`.
4. Update all path-sensitive Rust files from §2:
   - `runtime/context-telemetry/tests/guard.rs`: walk up to workspace root (matching `tracing_utils/path.rs`) so it never breaks on depth changes.
   - `runtime/context-daemon/src/ts_signals.rs`: walk up to workspace root, update `DIR` to `"../../packages/context-types/src/generated/signals"`, update `CRATES` paths to `["crates/context-trace", "crates/context-read", "crates/context-search", "crates/context-insert", "runtime/context-daemon"]`.
   - `runtime/context-api/src/lib.rs`: update `ts_export!` `export_to` to `"../../../packages/context-types/src/generated/"`.
   - `legacy/context-trace-legacy/src/graph/{visualization,snapshot,search_path}.rs`: update `export_to` to `"../../../packages/context-types/src/generated/"`.
   - `ngrams/src/tests/retention.rs`: update fixture path to `"/../crates/context-read/tests/fixtures/v3/scenarios.json"`.

#### Verification
- `cargo test` (all `default-members`) passes.
- All guard tests pass explicitly:
  - `cargo test -p context-trace crates_depend_only_on_lower_layers`
  - `cargo test -p context-trace only_insertion_and_the_reader_enable_the_edit_feature`
  - `cargo test -p context-trace no_normal_dependency_enables_test_api`
  - `cargo test -p context-telemetry --test guard`
  - `cargo test -p context-cli --test guard`
- TypeScript binding generation produces zero diff:
  - `cargo test -p context-api -p context-daemon --features context-api/ts-gen,context-daemon/ts-gen --lib export_bindings`
  - `cargo test -p context-daemon --features ts-gen ts_signals`
- Legacy tests still build and pass:
  - `cargo test -p context-trace-legacy -p context-search-legacy -p context-insert-legacy -p context-read-legacy --features legacy-tests,test-api`

---

### Phase 5 — Consolidate `[workspace.dependencies]` & `[workspace.package]`

Eliminate version drift and repeated relative path wiring across 19 manifests.

#### Steps
1. Add `[workspace.package]` to root `Cargo.toml` (`edition = "2024"`, shared metadata) and opt active crates into `edition.workspace = true` (keep `ngrams` and `legacy/*` on `edition = "2021"` unless explicitly migrated).
2. Add `[workspace.dependencies]` to root `Cargo.toml` for:
   - All internal workspace crates (`context-trace = { path = "crates/context-trace" }`, etc.), so member crates simply declare `context-trace.workspace = true` and never repeat relative `../../` paths.
   - Common external crates (`serde`, `serde_json`, `thiserror`, `tracing`, `tracing-subscriber`, `clap`, `tokio`, `ts-rs`, `bincode`, `chrono`, `fs2`, `itertools`, `pretty_assertions`, etc.).
3. Update member `Cargo.toml` files to inherit workspace dependencies while preserving exact per-crate `default-features` and `features` flags (carefully preserving the `no_max_level_features_of_tracing` and `no_normal_dependency_enables_test_api` invariants).

#### Verification
- `cargo test` (all `default-members`) passes.
- `cargo test -p context-telemetry --test guard` and `cargo test -p context-trace --lib guard` pass.
- `cargo tree --duplicates` shows reduced duplicate versions across active crates.

---

### Phase 6 — Package `packages/context-types` & Standardize Docs / `agents/`

#### Steps
1. **Finalize `packages/context-types/`:**
   - Add minimal `packages/context-types/package.json` (private or scoped package name, `types`/`exports` pointing to `src/generated/` or a barrel `src/index.ts`) and `packages/context-types/README.md` documenting the exact regeneration commands (`export_bindings` and `ts_signals`).
2. **Update root `README.md`:**
   - Remove stale references to `deps/petgraph/README.md` and `.gitmodules`.
   - Rebuild the Repository Map table grouped by `crates/`, `runtime/`, `tools/`, `ngrams/`, `legacy/`, `packages/`, `research/`, and `agents/plans/`.
   - Update all crate links, install commands, and guard test paths.
3. **Add missing crate READMEs:**
   - Add concise `README.md` files for `crates/context-trace-macros/` and `tools/context-bench/`.
4. **Clarify `docs/` vs `agents/` in `crates/context-read/`:**
   - Document the convention in root `README.md`:
     - `<crate>/agents/plans/` — implementation plans + `INDEX.md` (workspace-wide plans in root `agents/plans/`).
     - `<crate>/docs/` or rustdoc — human-facing architecture/usage docs.
   - Consolidate or archive one-off `crates/context-read/agents/{interviews,responses,analysis}/` (or keep as archived reference with a short `crates/context-read/agents/README.md` explaining what is active vs historical).

#### Verification
- Every link in root `README.md` resolves to an existing file.
- `cargo doc --no-deps` builds cleanly.
- Full verification run: `cargo test` + `cargo build --all-targets`.

---

## 4. Risks & Mitigations

| Risk | Mitigation |
| --- | --- |
| External references in parent `context-engine` repo break when crate paths move | Search `context-engine` for `context-stack/` path references before merging Phase 2–4; update parent scripts/docs/CI in the same coordination window. |
| `ts-rs` exports write to wrong directory after moving `context-api`, `context-daemon`, or `context-trace-legacy` | Run both `export_bindings` and `ts_signals` immediately in Phase 4 and assert `git status` shows zero unexpected files and zero diff in `packages/context-types/src/generated/`. |
| Nightly Cargo build cache bloat during multi-phase moves | After Phase 4, run `cargo clean -p context-http -p context-cli -p context-mcp -p context-daemon -p context-api -p context-telemetry` (per workspace build-dir guidance) or remove stale `target/debug/build/*` dirs. |
| Frozen `legacy/*` crates accidentally modified beyond path updates | Limit `legacy/*` edits strictly to `Cargo.toml` paths and `export_to` prefixes; verify with `git diff legacy/` and run `--features legacy-tests,test-api`. |

---

## 5. Recommended Execution Order Summary

1. **Phase 1** — Hygiene cleanup & `.gitignore` (quick, zero-risk PR)
2. **Phase 2** — Extract `tools/context-editor` (cleans `Cargo.lock` before reorganizing)
3. **Phase 3** — Flatten `tools/` (small, self-contained path update)
4. **Phase 4** — Group crates into `crates/`, `runtime/`, `legacy/` (core structural move)
5. **Phase 5** — Consolidate `[workspace.dependencies]` & `[workspace.package]`
6. **Phase 6** — `packages/context-types` metadata + `README.md` & `docs/`/`agents/` alignment
