# Plan: transport scope cleanup and usability fixes

**Date:** 2026-12-02 · **Status:** ✅ done (2026-12-02, §7; VS Code chat check pending) ·
**Precedes:** [20261201_PLAN_CONTEXT_DAEMON](20261201_PLAN_CONTEXT_DAEMON.md)
(which builds on the smaller command set and the fixed shell) ·
**Scope:** `context-api`, `tools/cli/context-cli`, `tools/http/context-http`,
`tools/mcp/context-mcp`, `packages/context-types` (generated bindings);
in `context-trace` only the two helpers moved there from `context-api`
(S3, S4).

Out of scope:

- changes to the data model or to the algorithms of
  `context-{search,insert,read}`;
- statistical features (counts, ranked contexts, predictions). Occurrence
  counts will be per-vertex graph data, maintained by the algorithmic
  crates, in a later plan; the transports will then pass them through;
- the store daemon, connection modes and locking (daemon plan).

## 1. Objective

`context-api` is the interface to the graph. It routes requests, reads
stored data and formats results. Graph algorithms belong in the
algorithmic crates (`context-{trace,search,insert,read}`), where they are
general and optimized.

1. **Cleanup:** remove the commands that compute graph algorithms inside
   `context-api` and are not yet provided by the algorithmic crates, and
   move duplicated graph code into `context-trace`.
2. **Usability:** make the remaining commands usable for exploring a
   graph: full vertex text on demand, shell parsing that accepts vertex
   references, and clearer output.

Every change is a removal, a move, or formatting and parsing. No change
adds computation to the transports.

## 2. Evidence

On the `test` graph (`context-cli create test --recursive --file
context-read`: 2,428 inputs, 3.8 M chars, 312,469 vertices), on
2026-12-01:

| Observation | Consequence |
|---|---|
| `search e --view occurrences` prints "at least 1 occurrence"; `grep -roF e` finds 138,792 | the occurrence enumeration stops at its work budget and then reports a misleading total (S1) |
| `stats` returns 16 KB of JSON (about 1,800 histogram rows) from a full vertex scan per request | half of the MCP output budget, computed in the transport (S2) |
| `vertex test '#36'` cuts the label at 80 chars; there is no option for the full text | an input or composition cannot be read back in full (U1) |
| the shell line `vertex test #36` fails with a missing `<VERTEX>`; with a default graph it runs `vertex test test` | vertex references cannot be typed unquoted in the shell (U2) |

## 3. Cleanup: graph algorithms in the transport layer

An inventory of every function in `context-api/src/ops` and in the front
ends found graph traversal only in `context-api/src/ops`. The front ends
format results and pass requests through.

| # | Code | What it does | Problem | Change |
|---|---|---|---|---|
| S1 | `ops/search.rs`: `enumerate` (`:284`), `Reach`, `contexts` (`:327`), `query_len`, `occurrences` (`:381`), `LineCounter`; `ops/text.rs`: `snippet` (`:117`), `DEFAULT_CONTEXT_WIDTH`, `DEFAULT_MAX_VISITED` | breadth-first climb over all parent occurrences from the match, deduplicated by `(ancestor, offset)` and bounded by `max_visited` (100,000); the `contexts` and `occurrences` views list and count the result | a naive occurrence enumeration and count, recomputed per request and limited only by the budget; wrong totals once the budget is hit | **remove** the views `contexts` and `occurrences`; the types `ContextList`, `ContextItem`, `OccurrenceList`, `OccurrenceItem`, `Snippet`; `Limits::{context_width, max_depth, max_visited}`; `SessionConfig::max_visited_cap` and the server's `--max-visited`; the CLI options `--view contexts\|occurrences`, `--width`, `--max-depth`; the MCP and HTTP parameters (`width`); `context-api/tests/acceptance/contexts.rs` except `parents_are_the_compositions_containing_the_vertex` (move it to `search.rs`); the matching cases in the other tests. `search` keeps the views `summary`, `path` and `parents`. |
| S2 | `ops/info.rs`: `stats` (`:53`) | scans every vertex per request for a width histogram, a parent-count histogram and the average composition size | graph statistics computed by a full scan in the transport | **remove** the `stats` command (CLI `stats`, MCP `context_graph_info {stats}`, HTTP route) and `GraphStats`. `info` keeps the counts stored in the graph header (`GraphSummary`). |
| S3 | `ops/info.rs`: `validate` (`:140`), its retention part | re-implements the retention check G6 that `context-trace` has as `PositionedGraph::validate_retention` (`committed/graph.rs:133`, test builds only) | two implementations of one invariant | **move:** `context-trace` gets a release-build `retention_violations(inputs) -> Vec<CommittedIndex>`; `validate_retention` and `context-api`'s `validate` both use it. |
| S4 | `ops/text.rs`: `read_range` (`:50`) | reads a char range of a vertex by descending through the covering occurrence of each position | duplicates `Navigate::read_interval` (`context-trace/src/positioned/store/navigate.rs:140`), whose `read_into` (`:219`) scans occurrences from the first one | **move:** one range read in `context-trace`, the covering descent (its cost follows the range length and the nesting depth, not the vertex width). `read_interval`, `string_repr` and `context-api` use it. |
| S5 | `ops/read.rs`: `copy` (`:347`), `read --dry-run` | clones the whole graph (about 300 MB for `test`) for each dry-run read | expensive work in the transport | **remove** `dry_run` (CLI `--dry-run`, MCP and HTTP parameters, `ReadReport::dry_run`) until `context-read` can run a read whose staged overlay is discarded. |
| S6 | `ops/render.rs`: `subgraph` | breadth-first walk over stored children from a root, down to `depth`, bounded by the render gate | a bounded walk of stored edges for display | **keep** |

Kept, because they delegate to the algorithmic crates or only read stored
data: `search::find` (atom lookups, `find_ancestor`), `path_info`
(converts the search response), `info::parents` and `vertex` (stored
parents and composition), `inputs`, `text::resolve_vertex`
(`find_ancestor`), `export` and `import` (the `context-trace` interchange
format), `read_items` (`context_read::read_observed`).

**Compatibility.** The removals change the wire protocol: requests using
the removed views, commands or fields fail as unknown. `Limits` is
`#[serde(default)]` and does not deny unknown fields, so old clients that
send `max_visited` keep working; the field is ignored. The TypeScript
bindings lose the removed types; no package outside
`packages/context-types/src/generated` imports them.

## 4. Usability fixes

| # | Problem | Fix |
|---|---|---|
| U1 | No way to print a vertex's full text; labels are cut at 80 chars (`ops/text.rs:29`). | Arguments on the commands that show vertices, no new command:<br>• **`--label-width N\|full`**. `Limits::label_width` becomes a `LabelWidth` that serializes as a number or `"full"` (numbers keep parsing). Applies to every `TokenInfo` label.<br>• **`vertex --span A..B`**: the label is chars `A..B` of the vertex (`Limits::span: Option<Span {start, end}>`), read with the range read of S4. A span beyond the vertex width is an error that names the width.<br>• **`inputs --label-width N\|full`**: each `InputRecord` gets an optional `vertex: TokenInfo`, filled only when `label_width` is given.<br>Output stays bounded by the MCP `--max-output`; the CLI and HTTP print what was asked for. |
| U2 | Shell: in `vertex g #36` the `#36` is dropped, because `shell_words::split` (`context-cli/src/shell.rs:401`) treats a word starting with `#` as a comment; with a default graph the retry (`parse`, `:432`) then runs `vertex g g`. | The shell keeps POSIX quoting and escapes, but `#` starts a comment only at the start of a line (`line`, `:398`, already skips those lines). A small splitter in `shell.rs` replaces `shell_words::split`. In a one-shot CLI call, where bash applies its own rule, a missing `<VERTEX>` gets the hint to quote it: `'#36'`. |
| U3 | `show --root V --depth N` (the `render` command) lists the composites it stopped at under "Atoms:" (`context-api/src/ascii_graph.rs:74`). | "Leaves (not expanded):" when the depth limit cut the graph; "Atoms:" otherwise. |
| U4 | `vertex` shows overlapping children without explanation. | A header line in the CLI text output: `composition: N children (overlapping cover)`, and `(disjoint cover)` when the children do not overlap. |
| U5 | The READMEs and plans document the removed commands. | Update `context-api/README.md`, `context-cli/README.md`, `context-mcp/README.md`, `context-http/README.md` and the tool descriptions in `context-mcp/src/server.rs`; mark the removed views in `20261126_PLAN_CONTEXT_TOOLS`. |

## 5. Tasks and delegation

Four tasks. Each has an exclusive set of files, so they can run in
separate worktrees without conflicts, and a gate that must pass before
merging.

| Id | Task | Depends on | Files (exclusive) | Gate |
|---|---|---|---|---|
| T1 | **S-trace:** `retention_violations` in release builds; one range read (covering descent) used by `read_interval` and `string_repr`; tests and a comparison benchmark | — | `context-trace/src/positioned/{committed/graph.rs,store/navigate.rs}` and their tests, a bench in `context-trace/benches/` | `cargo test -p context-trace`; `cargo test -p context-trace --all-features` (context-trace has no `legacy-tests` feature; the legacy suites live in the frozen `*-legacy` crates) |
| T2 | **S-api:** S1, S2, S5 in `context-api` and all front ends; regenerate the bindings | — | `context-api/src/{command,session}.rs`, `context-api/src/ops/{search,info,read,text}.rs` (removals only), `context-api/src/types/`, `context-api/tests/acceptance/`, CLI `args/`, `output/`, `main.rs`, `backend.rs`, HTTP `routes.rs`, `args.rs`, `lib.rs`, MCP `server.rs`, `packages/context-types` | `cargo test -p context-api -p context-cli -p context-mcp -p context-http` |
| T3 | **U2, U3:** shell splitter and hint, render leaves | — | `context-cli/src/shell.rs`, `context-api/src/ascii_graph.rs` | `cargo test -p context-cli -p context-api` |
| T4 | **S3/S4 adoption, U1 and U4:** `context-api` uses `retention_violations` and the shared range read; `LabelWidth`, `span`, `inputs` labels across API, CLI, MCP and HTTP; the vertex header; regenerate the bindings | T1, T2 | `context-api/src/ops/{info,text}.rs`, `types/`, the CLI, MCP and HTTP argument files, `context-cli/src/output/`, `packages/context-types` | all four crates as in T2, plus `cargo test -p context-trace` |
| DOC | U5 | T2, T4 | READMEs, MCP tool descriptions, plan files | links and examples checked by hand |

**Order:** T1, T2 and T3 start in parallel; T4 follows T1 and T2; DOC
comes last. T2 and T4 both regenerate the bindings and touch
`types/`, so they run one after the other. U4 (vertex header) is in T4
because T2 also edits `context-cli/src/output/`; this keeps the file sets
of T1, T2 and T3 disjoint.

**Delegation.** One `general-purpose` agent per task, each in its own git
worktree, with the task row, the relevant section of this plan, the
gate, and the rules: no `cargo fmt` (match the existing vertical
style by hand), workspace builds exclude `context-editor-kernel` and
`sandbox-app`. A `code-review` agent reviews each branch before it is
merged. I merge, run the full gate (§6, "all"), and fill in §7.

## 6. Verification

| Task | Checks |
|---|---|
| T1 | • `retention_violations` returns the same vertices as the current `context-api` check and as `validate_retention` on every oracle fixture (`context_trace::positioned::fixtures`), including fixtures with an injected violation;<br>• the shared range read equals the slice of `string_repr` for every vertex of the oracle fixtures (all ranges for vertices up to 32 chars, 100 random ranges for larger ones);<br>• a Criterion bench on a large fixture: the shared read is not slower than `read_into` for prefixes and than the covering descent for ranges far from the start. |
| T2 | • the acceptance suite passes without the removed views;<br>• `search --view occurrences`, `search --view contexts`, `stats` and `read --dry-run` are rejected as unknown by the CLI (usage error), MCP (schema validation) and HTTP (400);<br>• a request JSON that still contains `limits.max_visited` parses;<br>• `git diff packages/context-types` only removes the listed types and fields;<br>• `grep -rnE "max_visited\|context_width\|max_depth\|OccurrenceList\|ContextList\|GraphStats\|dry_run\|Snippet" context-api/src tools/cli tools/http tools/mcp packages/context-types/src` finds nothing (the "dry run" comment in `context-api/src/progress.rs:113` is updated too). |
| T3 | • unit tests for the splitter: `vertex g #3` → `["vertex", "g", "#3"]`; `'#3'`, `"a b"`, `a\ b` keep POSIX meaning; `# comment` and `  # comment` are skipped; an unclosed quote is an error;<br>• a shell test (`context-cli/tests/`) running `vertex g #3` with and without `use g` resolves vertex 3;<br>• the one-shot `context-cli vertex g` (bash ate `#3`) prints the quoting hint;<br>• snapshot tests for "Leaves (not expanded):" with `show --root … --depth 1` and "Atoms:" without. |
| T4 | • `validate` on `test` reports the same result as before the change;<br>• `vertex g '#3' --label-width full` prints the whole text and equals the input file for an input vertex;<br>• `vertex --span A..B` equals that slice of the full text; a span beyond the width fails with the width in the message;<br>• `inputs g --label-width full --limit 1` contains the first input's full text, and without `--label-width` the output is unchanged;<br>• JSON `label_width: 80` and `"full"` both parse; MCP `--max-output` still truncates a full label item-wise;<br>• snapshot tests for the vertex header with overlapping and disjoint covers. |
| all | `cargo test -p context-trace -p context-api -p context-cli -p context-mcp -p context-http`; `cargo build --workspace --all-targets --exclude context-editor-kernel --exclude sandbox-app`. |
| manual, on `test` | `context-cli shell`: `use test`, `vertex #36 --label-width full`, `vertex #36 --span 0..200`, `inputs --label-width full --limit 2`, `show --root #36 --depth 1`; a VS Code chat uses `context_vertex` with `label_width: "full"` and gets a truncation note only above `--max-output`. |

## 7. Results

**Commits** (merged into `main`):

| Task | Commits |
|---|---|
| T1 | `91fc840` context-trace: release `retention_violations` and covering-descent `read_range` |
| T2 | `39beed0` remove contexts/occurrences views, stats, read dry-run; `72d01f0` reject unknown command fields; `a6c65d3` context-http: reject unknown query parameters; `00f6ec8` accept the removed `dry_run: false` from older clients |
| T3 | `aee07b4` shell: keep `#` inside lines, quoting hint; render: name unexpanded leaves |
| T4 | `74d3ea1` shared trace helpers, full labels and spans, vertex header; `5d8148e` shrinkable path labels, parent limits before labels |
| DOC | branch `transport-scope/doc`: READMEs of `context-api`, `context-cli`, `context-mcp`, `context-http`, `context-trace`; removal notes in `20261126_PLAN_CONTEXT_TOOLS`; this section |

**Deviations from §5:**

- T3 also touched `context-cli/src/main.rs` (the one-shot quoting hint)
  and `context-api/src/ops/render.rs` (whether the depth limit cut the
  graph, for "Leaves (not expanded):").
- T2 made `Command` reject unknown fields (`deny_unknown_fields`, so a
  removed option never runs as a different command), accepts
  `"dry_run": false` in `Request` for older clients (`true` fails with
  "`dry_run` was removed: reads always commit"), and the HTTP routes
  reject unknown query parameters (`known_params`, 400 `invalid_input`).
  `Limits` still ignores unknown fields (§3, Compatibility).
- T4 also added a parents limit with totals (`VertexInfo::parents_total`,
  `SearchResult::parents_total`; CLI `parents (3 of 133):`,
  `2 parents (of 133)`), label shrinking in the MCP output budget (long
  labels are halved and marked `label_truncated`), `VertexInfo::span` and
  `InputRecord::vertex`.
- The MCP tool descriptions in `context-mcp/src/server.rs` were updated
  with T2/T4, not in DOC.

**`read_range` bench** (T1, `context-trace/benches/read_range.rs`; median
time new / old scan `read_into`): wide vertex, prefix 64 to full: 0.78–0.81;
far range of 64: 0.31; far range of 4096: 0.79; nested vertex: 0.87–0.94,
prefix 64 roughly a tie (0.84–1.14 on a loaded machine). `context-api`'s
former own descent was 5–8× slower than both.

**Gate:** `cargo test -p context-trace -p context-api -p context-cli
-p context-mcp -p context-http`: 303 passed, 0 failed; `cargo build
--workspace --all-targets --exclude context-editor-kernel --exclude
sandbox-app`: ok.

**Manual check on `test`** (2,428 inputs, 312,469 vertices; release CLI,
load about 2 s):

- `vertex #36 --label-width full` prints the whole 98-char input, header
  `composition: 39 children (overlapping cover)`;
- `vertex #36 --span 10..40` prints that slice; `--span 0..120` fails with
  "span 0..120 is outside vertex #36 of width 98";
- `inputs --label-width full --limit 1` prints the full text of input 0;
- `show --root #36 --depth 1` lists "Leaves (not expanded):";
- `vertex e --limit 3` prints `parents (3 of 133):`;
  `search "fn read" --view parents` lists 2 parents;
- `validate` reports "valid";
- the one-shot `context-cli vertex test` prints
  `hint: in bash, quote vertex references: '#36'`.

**Pending:** the VS Code chat check (`context_vertex` with
`label_width: "full"`). The installed `~/.cargo/bin/context-mcp` is an old
build: reinstall it (`cargo install --path tools/mcp/context-mcp`) and
restart the MCP server first.
