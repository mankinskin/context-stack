# Plans Index — context-api and tools

Plans for `context-api` and the tools built on it (`context-cli`,
`context-http`, `context-mcp`).

## Active Plans

| Date | File | Status | Summary |
|------|------|--------|---------|
| 2026-11-26 | [20261126_PLAN_CONTEXT_TOOLS](20261126_PLAN_CONTEXT_TOOLS/README.md) | ✅ implemented (2026-11-26, README §10); follow-up: reader performance | Tools on the positioned stack, replacing the legacy row backend: single-file `.ctx` graph store with index-preserving serde (context-trace `serde` feature) and atomic saves; `context-api` v2 command model (`read` is the only mutation; search views summary/path/contexts/occurrences; gated ascii/dot/mermaid render); standalone CLI; HTTP + WebSocket server with events; client mode with server discovery and shell; typed MCP tools (local or proxy). Six stages with verification against the oracle and brute-force search; examples incl. out-of-scope features. |
| 2026-11-28 | [20261128_PLAN_READ_PROGRESS](20261128_PLAN_READ_PROGRESS.md) | ✅ implemented (2026-11-30, §9) | Live read progress with ETA: additive `read_progress` fields (phase, label, request totals), per-request `execute_observed`, shared tracker in `context-api`, timer-redrawn stderr bar from 1 kB, request ids for streamed HTTP reads and CLI batches, MCP progress notifications; file-level changes and tests. |
| 2026-12-01 | [20261201_PLAN_CONTEXT_EXPLORATION](20261201_PLAN_CONTEXT_EXPLORATION.md) | 📋 ready | Make exploration usable beyond grep, checked on the `context-read` graph (2,428 inputs, round-trip exact): bucketed stats, correct budget lower bounds, shell `#` fix, `text` command; occurrence counts, contexts ranked by count and left/right continuation distributions (the basis for later prediction), checked against a brute-force oracle. MCP runtime after lease mode (ff1f127): idle eviction, writers that wait for the lock, per-call server discovery, and a shared auto-started store daemon so that chat sessions share one in-memory graph. |
