# 02 — `context-read`: single sequences and sets

## 1. Today

- Public: `read(graph, chars) -> Option<Token>`, `read_traced` (returns
  the steps), `read_observed(graph, chars, FnMut(&Step))`
  (`context-read/src/read.rs` l. 44–97).
- The daemon loops over items and calls `read_observed` once per item
  (`context-daemon/src/ops/read.rs` l. 240).
- The reader writes the shared graph only to add atoms
  (`stage/overlay/handle.rs` l. 84) and to commit the stage at the end of
  a sequence (l. 139); between, the committed graph is read-only
  (`root.rs` l. 310 asserts it in tests).

## 2. Target API

`context-read/src/reader.rs` (new) and `src/signals.rs`, exported from
`lib.rs`. The reader reports only through `tracing` (01, T23): spans and
typed signals; it holds no observer and takes no callback.

```rust
/// Reads sequences into a graph.
pub struct Reader<'g> { graph: &'g PositionedGraphRef }

impl<'g> Reader<'g> {
    pub fn new(graph: &'g PositionedGraphRef) -> Self;
    /// Read one sequence; `None` if it is empty. Span `sequence{sequence: 0, chars}`.
    pub fn read(&self, sequence: &str) -> Option<Token>;
    /// Read an unordered set. The order of reading is unspecified;
    /// result `i` is the token of `sequences[i]` (`None` if empty); equal
    /// sequences get the same token. Span `read_set{sequences, chars}`.
    pub fn read_set<S: AsRef<str>>(&self, sequences: &[S]) -> Vec<Option<Token>>;
}

// src/signals.rs (target context::read)
signals! {
    #[signal(name = "read.set", level = DEBUG)]      pub struct ReadSet { pub sequences: usize, pub chars: usize }
    #[signal(name = "read.sequence", level = DEBUG)] pub struct ReadSequence { pub sequence: usize, pub chars: usize }
    #[signal(name = "read.step", level = TRACE)]     pub struct ReadStep { pub sequence: usize, pub kind: StepKind, pub width: usize, pub root: usize, pub dissolved: usize, pub discarded: usize, pub stabilized: usize }
    #[signal(name = "read.done", level = DEBUG)]     pub struct ReadDone { pub sequence: usize, pub token: Option<usize>, pub width: usize }
}
```

The per-sequence chars of a set are known to the caller (it passed the
sequences); `read.set` carries only totals, so signals stay flat.

Implementation shape:

```rust
pub fn read_set<S: AsRef<str>>(&self, sequences: &[S]) -> Vec<Option<Token>> {
    let _set = tracing::debug_span!("read_set", sequences = sequences.len(), chars = total).entered();
    emit!(ReadSet { sequences: sequences.len(), chars: total });
    sequences.iter().enumerate().map(|(index, s)| self.read_indexed(index, s.as_ref())).collect()
}

fn read_indexed(&self, index: usize, sequence: &str) -> Option<Token> {
    let chars = sequence.chars().count();
    let _span = tracing::debug_span!("sequence", sequence = index, chars).entered();
    emit!(ReadSequence { sequence: index, chars });
    let token = read_steps(self.graph, sequence.chars(), |view| emit!(ReadStep::of(index, &view.step)));
    emit!(ReadDone::of(index, token));
    token
}
```

- The reader loop (`read_steps`) is not changed; its private callback
  stays (it feeds the per-step tests of `src/tests/steps.rs`).
- `read(graph, chars)` stays as the minimal call (benches, tests).
- `read_observed` and `read_traced` are removed. Callers record with
  `context_telemetry::test::span` / `Recorder` and decode `ReadStep`:
  `context-read/src/tests/observed.rs`, `tests/reader_behavior.rs`
  (`trace_scenario`, `trace_input`), `src/bin/read_scaling.rs`,
  `benches/*.rs`, `context-daemon/src/ops/read.rs`.
- `Cargo.toml`: dependency `context-telemetry`. README: the API section
  shows `Reader`, `read_set` and how to record its signals.

## 3. Tests (`context-read/src/tests/reader.rs`, `tests/reader_behavior.rs`)

| Test | Checks |
|------|--------|
| `read_set_matches_the_oracle_in_any_order` | For every v3 scenario with ≥ 2 inputs (`load_positioned`): `read_set` in the given order, reversed and rotated by one gives a graph with `diff(&fixture.graph, &graph.to_interchange())` empty, `validate()` ok and `validate_retention(tokens)` ok. Review item Q3 if another order fails. |
| `read_set_returns_tokens_by_input_index` | `["abc", "", "ab", "abc"]` → `[Some(t), None, Some(u), Some(t)]` with `text(t) == "abc"`, `text(u) == "ab"` |
| `recording_does_not_change_the_graph` | the same set with no sink and under a `Recorder` gives equal interchange |
| `signals_frame_each_sequence` | `read.set` first; per index exactly one `read.sequence`, then its `read.step`s, then `read.done`, all inside span `sequence{sequence}`; `root` non-decreasing within a sequence and equal to `chars` at the last step; empty sequences have no `read.step` |
| `reader_read_equals_read` | `Reader::read(s)` and `read(graph, s.chars())` give equal graphs and tokens |

All run on fixture-sized inputs (unit time budget, 500 ms).
