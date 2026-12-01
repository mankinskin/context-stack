# Plan: usable context exploration and an efficient MCP runtime

**Date:** 2026-12-01 · **Status:** 📋 ready ·
**Scope:** `context-api`, `tools/cli/context-cli`, `tools/mcp/context-mcp`,
`tools/http/context-http`, `packages/context-types` (generated bindings).
No change to the graph algorithms (`context-{trace,search,insert,read}`).

## 1. Goal

The context tools should be useful for exploring a corpus, not only for
finding strings. Finding occurrences (grep) stays supported. Beyond that, a
user or an agent should be able to answer these questions:

- How often does a string occur, and in which repeated, larger contexts?
- What usually comes before or after it, with counts and probabilities?
  This is the basis for later statistical prediction and text generation.
- What text does a vertex or an input range hold, in full?

The graph already stores the answers: every repeated substring is a vertex,
and its parents are the contexts it occurs in. The tools do not expose them
yet. Agents also run the tool as an MCP server, so the plan includes a
runtime that does not keep one full copy of every graph per chat session.

Non-goals: text generation, model training, and explaining neural language
models. This plan builds the counts and the continuation distributions those
features will need (§6, X1–X3), and leaves the features themselves to a
later plan. The plan also does not change the `.ctx` file format.

## 2. Evidence: the `test` graph

The `test` graph was built with
`context-cli create test --recursive --file context-read`. Checks made on
2026-12-01:

| Check | Result |
|---|---|
| inputs | 2,428, the same as the number of files in `context-read` (2,342 are JSON fixtures) |
| chars | 3,849,884 (3,854,850 bytes; the difference is multibyte UTF-8) |
| `validate` | valid |
| each input's top vertex text compared with its file | 2,428 / 2,428 identical |
| occurrence totals compared with `grep -roF` | equal for `QuerySegment` 17, `ReadCtx` 35, `the` 7,302, `impl<` 46, `fn main()` 4, `"name"` 2,342 (in 5 files), absent string 0 |
| size | 312,469 vertices, `.ctx` file 19 MB, **298 MB of memory** after loading |
| one CLI command | **2.2 s**, nearly all of it loading the graph (`info` reads only the header: 5 ms) |
| `stats` JSON | 16 KB (about 1,800 histogram rows), half of the 32 KiB MCP output budget |
| `search e --view occurrences` | "at least 1 occurrence (work budget hit)"; `grep` finds 138,792 |

The graph is correct. The problems are in how the tools expose it and how
they run.

## 3. What the tools do today

All three tools go through `context_api::Session::execute(Request)`
(`context-api/src/session.rs`). Commands are defined in
`context-api/src/command.rs`:

| Area | Commands | What they are for |
|---|---|---|
| lifecycle | `new`, `list`, `info`, `delete`, `save`, `close` | managing graphs in a store (`.context-engine/<name>.ctx`) |
| mutation | `read`, `create` (`--recursive`, `--glob`, `--split lines/paragraphs`); progress bar and ETA from 1 kB | indexing text; the only operations that add vertices |
| search | `search` with views `summary` (vertex, inside a host, partial, not found), `occurrences` (input, line, column, snippet), `contexts` (ancestor vertices, narrowest first), `parents`, `path` | finding exact substrings and their positions |
| inspection | `vertex` (composition and parents), `inputs`, `stats` (width and parent histograms), `validate`, `show`/`render` (ascii, dot, mermaid, json; capped at 200 vertices) | looking at the graph's structure |
| transfer | `export`, `import` (v3 interchange, native) | moving graphs between stores |

How the tools run:

- **CLI:** one-shot commands, `shell` (reads commands from stdin when it
  is not a terminal), and client mode (`--server`, or auto-discovered via
  `<graph>.ctx.server.json`, `tools/cli/context-cli/src/backend.rs:125`).
- **HTTP:** `context-cli serve`. Keeps graphs open with exclusive locks,
  sends events over WebSocket, saves `on-read`, on an `interval`, or
  `manual`.
- **MCP:** the stdio `context-mcp` binary or `context-cli mcp` runs in
  process. `context-cli mcp --server URL` runs as a proxy
  (`tools/cli/context-cli/src/mcp.rs:33`). Tools: `list_graphs`,
  `graph_info`, `create_graph`, `read`, `search`, `vertex`, `render`,
  `execute`, `help`.

In short: the tools index text and give exact, position-accurate substring
search. They show the raw graph (vertices, compositions, parents), but not
what it means statistically: counts, the most common contexts, and
continuations.

## 4. MCP runtime: how locking changed and what is still wrong

### 4.1 The recent changes

- **`f2ba6c8`** added `.mcp.json`. VS Code starts
  `context-mcp --store .context-engine --allow-fs .` over stdio, **one
  process per chat session**, and keeps idle processes alive. Three were
  running during this investigation.
- **`ff1f127`, lease mode** (`SessionConfig::lease`,
  `context-api/src/session.rs:92`, turned on in
  `tools/mcp/context-mcp/src/lib.rs:78`). Before this commit, a kept-open
  graph held an exclusive `flock` for the whole life of the process, so
  the first MCP server locked every other server and the CLI out. Now:
  - graphs are loaded **without a lock** (`GraphStore::load`,
    `store/mod.rs:308`) and cached;
  - before each query, `Session::refresh` (`session.rs:421`) compares a
    `FileStamp` (length, mtime, inode; `store/mod.rs:417`) and **reloads
    the whole file** if another process saved it;
  - a mutation calls `Session::writer` (`session.rs:456`). It takes the
    exclusive lock with `try_lock` (it fails right away with `Locked`
    instead of waiting, `store/mod.rs:210`), reloads a stale graph, runs,
    **always saves**, and releases the lock when the `Writer` guard drops;
  - saves replace the file atomically, so a reader without a lock always
    sees one complete version.

This is correct: the test `leased_sessions_share_graphs` covers it, and
several chat sessions can now share a store. It is not efficient.

### 4.2 Remaining problems

| # | Problem | Effect on `test` |
|---|---|---|
| M-a | Every MCP process keeps its own copy of every graph it has touched, for as long as the process lives (idle processes are kept alive) | 298 MB per chat session that used `test` |
| M-b | Any save by another process (a read in another chat, or a CLI `read`) makes every cached copy stale; each server then reloads the whole file on its next query | 2.2 s pause and up to 2× memory during the reload, in each server |
| M-c | Concurrent writers fail immediately with `Locked` (`try_lock`); a long read in one chat makes reads in every other chat fail | agents see errors instead of waiting |
| M-d | The MCP plan says local mode auto-discovers a server like the CLI does (`05_MCP.md` §5.3), but only the CLI implements it (`backend.rs:125`). With `context-cli serve` running, MCP processes still load their own copies, and their writes fail with `Locked` because the server holds the lock | no single shared instance |
| M-e | Load time: 2.2 s for 19 MB is dominated by decoding (`file::read`); it is paid by every process and on every reload | every stale query and every CLI command |
| M-f | The `context-mcp` README still says "Graphs stay open (and file-locked)" | outdated documentation |

### 4.3 Proposed runtime

The aim is **one in-memory instance per store, shared by all MCP sessions,
the CLI and the shell**. The building blocks already exist (server, proxy
mode, discovery files); what is missing is starting the server
automatically and routing to it.

| Step | Change | Why |
|---|---|---|
| R1 | **Idle eviction in lease mode.** Drop cached graphs that have not been used for `--idle-evict` (default 10 min). In lease mode a cached graph is never dirty or locked, so dropping it is safe. | Fixes M-a for idle chats. Small and local to `Session`. |
| R2 | **Writers wait for the lock.** `writer` retries the exclusive lock with backoff up to `--lock-wait` (default 30 s; 0 keeps today's behaviour) and sends MCP progress "waiting for the graph lock held by …". | Fixes M-c. |
| R3 | **Per-call discovery in local MCP.** Before running a command, check `<graph>.ctx.server.json` (the CLI's `client::discover`). If a live server holds the graph, forward the request through `RemoteBackend`, as the CLI does. | Fixes M-d, and makes the plan's statement true. |
| R4 | **Shared store daemon.** Add `context-mcp --shared` (and later make it the default in `.mcp.json`). On start, the stdio process looks for `<store>/.server.json`. If none exists, it starts `context-cli serve --store … --idle-exit 15m` as a detached process; a `<store>/.server.lock` prevents two processes from starting it at once. The stdio process then runs as a thin proxy (a few MB). The server registers itself at the store level, not per graph, so the CLI and the shell find it too. | Fixes M-a, M-b and M-c together: one copy in memory, no reloads, writes serialized inside one process, and read progress from any client is visible to all. |
| R5 | **Load-time profile.** Measure `file::read` (decode, parent index rebuild, allocation) with `read_scaling`-style timing on `test.ctx`; set a target (≤ 0.5 s for 19 MB) and decide on fixes in a follow-up. | M-e; costs time only until R4 is in place, but CLI one-shots keep paying it. |
| R6 | Update the documentation: the `context-mcp` README, `05_MCP.md` §5.3, and `.mcp.json` examples for `--shared`. | M-f |

Rejected alternatives:

- **mmap'd read-only snapshots shared between processes.** Needs a new file
  format, a large change.
- **Streamable-HTTP MCP endpoint (`/v1/mcp`) only.** Agent hosts cannot
  start the server themselves. It stays an option on top of R4, once a
  daemon exists anyway.

## 5. Usability problems in the current output

| # | Problem | Where | Fix |
|---|---|---|---|
| U1 | `stats` lists one histogram row per distinct width (about 1,800 rows, 16 KB) | `context-api/src/ops/info.rs:57` (`stats`) | Power-of-two buckets (`1`, `2–3`, `4–7`, …) in a new `width_buckets` / `parent_buckets` field. Keep the exact maps only with `--detail`, or drop them from MCP output. Add `top_parents` (the vertices with the most parents). |
| U2 | With the budget hit, the CLI prints "at least N" with N = items shown (1), not the number already found | `tools/cli/context-cli/src/output/search.rs:170`, `context-api/src/ops/search.rs:431` (`total: None`) | Return `total_lower_bound` (offsets found so far) next to `total`; print "at least 9,812 occurrences (budget 100,000 visits hit; raise with --max-visited)". Expose `--max-visited` in the CLI and as an MCP parameter, capped by the session's `max_visited_cap`. |
| U3 | `contexts` lists ancestor vertices narrowest first, so the first results are one char wider than the query (`` ReadCtx` ``, `` `ReadCtx` ``) | `ops/search.rs:327` | See X2: rank by frequency, with `min_width`, and optionally `--lines` (the whole source line). |
| U4 | Labels are cut at 80 chars; there is no way to print a vertex's or an input's full text except `--label-width 100000000` | `ops/text.rs:29` | A new `text` command and MCP tool `context_text`: the full text of `#index`, or of an input (`input_id`, optional `lines a..b` or `offset/len`), with a size budget. |
| U5 | In `shell`, `vertex test #36` loses the argument ("missing <VERTEX>"), because `shell_words` treats `#` at the start of a word as a comment. In bash, `#36` also needs quoting. | `tools/cli/context-cli/src/shell.rs:401` | Treat `#` as a comment only at the start of a line (already checked at line 398): escape a `#` that starts a word before `shell_words::split`. Also accept `@36` as an index reference everywhere (`VertexRef` parsing), which needs no quoting in bash. |
| U6 | `show --root X --depth 1` prints the children it stopped at under "Atoms:", but they are composites | `context-api/src/ascii_graph.rs:74` | Label them "Leaves (not expanded):" when depth-limited, and "Atoms:" only for real atoms. |
| U7 | `vertex` shows overlapping children (offsets 0, 1, 6, 8, 9, …) without explanation, and no counts | `ops/info.rs` (`vertex`) | A header line "composition: N children, overlapping cover"; add `occurrences` (X1) and `inputs` (number of inputs containing it). |
| U8 | A partial search (`fn read_scaling`: 9 of 15 chars) gives no occurrences or contexts at all | `ops/search.rs` (`Found::start` returns `None` for `Partial`) | For a partial match, report the matched prefix (`fn read_s`) and let the views run on it, marked `"on": "prefix"`. |
| U9 | Every one-shot CLI command pays the 2.2 s load | — | Fixed by R4 (the CLI auto-discovers the shared daemon). Until then, print one hint on stderr when loading takes more than 1 s: "tip: `context-cli serve` keeps the graph loaded". |

## 6. Exploration features

All of these are additive changes to the API, so existing JSON stays valid.
The TypeScript bindings in `packages/context-types` are regenerated.

### X0. Brute-force oracle for queries (do first)

Add a test helper in `context-api/tests/acceptance`. It rebuilds every
input's text from the graph (already shown to be exact in §2) and computes
the expected answers by plain string scanning: occurrence positions, counts,
the k chars to the left and right of each occurrence, and contexts at line
granularity. Every X feature is checked against it on generated corpora and
on a fixture corpus of about 50 kB (a slice of `context-read` docs and
sources).

### X1. Occurrence counts

`count(q)` is the number of distinct positions of `q` in the read inputs.
The current climb (`enumerate`, `ops/search.rs:284`) already finds them. It
visits `(vertex, offset)` pairs, and the same text position can be reached
over several parents because compositions overlap, so it removes
duplicates. That is why a simple sum over parents would count some
positions twice.

- Add `count` (exact, or `lower_bound` + `budget_hit`) to the search
  `summary` and to `vertex` output.
- **Measure** the cost against the budget on `test`, for queries ranked by
  frequency (`e`, ` `, `the`, `fn `, `ReadCtx`). If frequent atoms hit the
  budget, add a per-graph cache of the input position sets
  (`HashMap<VertexIndex, Arc<[u32]>>` per input, invalidated by
  generation), built lazily per query. Do not try an exact count without
  removing duplicates.

### X2. Ranked contexts

`search q --view contexts --rank count [--min-width W] [--lines]`:

- For every ancestor `A` reached by the climb, compute `count(A)` from the
  ancestors above it. All of them are in the reach, so the work is a pass
  from the inputs downward over the reach and needs no second climb.
- Sort by `count` (descending), then by width. Show `A`'s text with `q`
  marked.
- `--lines` groups occurrences by their whole source line instead of by
  vertex.

Example (shape only):

```text
$ context-cli search test 'ReadCtx' --view contexts --rank count --min-width 12
found: vertex #5504 "ReadCtx" (width 7), 35 occurrences in 9 inputs
  count  width  context
     11     14  pub struct [ReadCtx]
      7     21  impl<'a> Iterator for [ReadCtx]
      4     16  `[ReadCtx]` struct
```

These are the repeated, larger contexts the graph learned. grep cannot
produce them without extra processing.

### X3. Continuations (left and right)

`search q --view next [--side right|left] [--chars K | --vertex]`:

- For each occurrence, take the next (or previous) `K` chars (default 1),
  or the next vertex of the enclosing input's cover (`--vertex`).
- Group, count, and report the probability `count / total`, sorted
  descending.
- When the budget is hit, mark the result `sampled`.

```text
$ context-cli search test 'fn ' --view next --chars 4
found: vertex #… "fn " — 412 occurrences
  p      count  next
  0.083     34  new(
  0.051     21  from
  0.039     16  read
  …
```

This is the empirical P(next | context). The prediction work later builds on
it: backing off to shorter contexts when a context is rare, choosing among
continuations, and comparing with a language model's next-token
distribution.

### X4. Frequent vertices (gated)

`stats --top N --min-width W`: the most frequent vertices, which shows the
vocabulary the graph learned. This needs `count` for many vertices, so it
is built only after X1's measurement shows that a cached count over all
vertices is affordable (target: ≤ 2 s and ≤ 100 MB extra on `test`).
Otherwise drop it.

### MCP surface

- `context_search` gets `rank`, `min_width`, `lines`, `side`, `chars`,
  `max_visited` and the new view `next`.
- New tool `context_text` (U4).
- `context_graph_info` returns the bucketed stats (U1).
- Rewrite `context_help` with a short exploration workflow: summary → count
  → contexts ranked by count → next → text.
- All results stay within `--max-output`.

## 7. Tasks

| Id | Task | Depends on | Files (main) |
|---|---|---|---|
| T1 | U1, U2, U5, U6, U7 (without counts), U9 hint | — | `ops/info.rs`, `ops/search.rs`, `types/mod.rs`, `context-cli/src/output/*`, `shell.rs`, `ascii_graph.rs`, `VertexRef` parsing |
| T2 | U4 `text` command and `context_text` tool | — | `command.rs`, `ops/text.rs`, CLI args/output, `context-mcp/src/server.rs` |
| T3 | R1 idle eviction, R2 lock wait, R6 docs | — | `session.rs`, `store/mod.rs`, `context-mcp/src/lib.rs`, READMEs |
| T4 | R3 per-call discovery, R4 shared daemon | T3 | `context-mcp/src/{lib,main}.rs`, `context-cli/src/{mcp,serve,backend}.rs`, `context-http/src/state.rs` (store-level registration), `context-api/src/client.rs` |
| T5 | R5 load-time profile (measurement and proposal only) | — | `context-api/src/store/file.rs` |
| T6 | X0 oracle harness | — | `context-api/tests/acceptance/` |
| T7 | X1 counts + measurement; U7 counts; U8 partial prefix | T6 | `ops/search.rs`, `ops/info.rs` |
| T8 | X2 ranked contexts, X3 continuations, MCP parameters and help | T7 | `ops/search.rs`, `command.rs`, `context-mcp/src/{server,params}.rs`, CLI |
| T9 | X4 (only if T7's measurement passes the gate) | T7 | `ops/info.rs` |

## 8. Verification

| Task | How it is verified |
|---|---|
| T1 | Unit tests: bucket boundaries; `total_lower_bound` ≥ items shown, and equal to the number of offsets found when the budget is hit; shell line `vertex g #3` parses to `#3` while `# comment` lines are still skipped; `@3` resolves like `#3`; depth-limited ascii shows "Leaves". CLI snapshot tests for the changed text output. **Check:** `context-cli --format json stats test` ≤ 2 KB. |
| T2 | Unit tests: text of a vertex equals its label at unlimited width; input line ranges equal the corresponding file lines (oracle). MCP tool test in `tools/mcp/context-mcp/tests/tools.rs`. |
| T3 | Session tests: an evicted graph reloads transparently and gives the same answers; a writer waits while another session holds the lock and succeeds after it is released; `--lock-wait 0` keeps `Locked`. The existing `leased_sessions_share_graphs` still passes. **Check:** RSS of an idle MCP process drops to a few MB after the eviction period. |
| T4 | Integration test: two stdio MCP clients with `--shared` start exactly one daemon (race-safe); a read through client A is seen by client B without a reload; the CLI auto-routes to the daemon; the daemon exits after the idle period and removes its discovery file; a stale discovery file (dead pid) is ignored. **Check:** three chat sessions on `test` keep one 298 MB process plus proxies of a few MB each. |
| T5 | Report in this plan (§9): time split of `file::read` on `test.ctx`, with a proposed fix and its expected gain. |
| T6 | The oracle reproduces the §2 grep counts on the fixture corpus. |
| T7–T8 | Property tests against the oracle (random inputs over small alphabets, so overlaps are frequent; random queries, including ones absent from the graph): exact `count` equals the oracle; with a small `max_visited`, `lower_bound` ≤ the oracle count; ranked context counts equal the oracle's counts of the context string; `next` distributions equal the oracle's (`--chars 1..4`, both sides). On `test`: `count(the)` = 7,302 and `count(ReadCtx)` = 35 match grep, and the measured costs are recorded in §9. |
| all | `cargo test -p context-api -p context-cli -p context-mcp -p context-http`; regenerate the bindings and check that `packages/context-types` has only additive changes; `cargo build --workspace --all-targets --exclude context-editor-kernel --exclude sandbox-app`. |

## 9. Results

(to be filled during implementation)
