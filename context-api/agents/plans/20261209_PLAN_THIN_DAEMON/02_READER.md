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

`context-read/src/reader.rs` (new), exported from `lib.rs`:

```rust
/// Reads sequences into a graph and reports to an observer.
pub struct Reader<'g, O = NoObserver> {
    graph: &'g PositionedGraphRef,
    observer: O,
}

impl<'g> Reader<'g> {
    pub fn new(graph: &'g PositionedGraphRef) -> Self;
}

impl<'g, O: Observer<ReadEvent>> Reader<'g, O> {
    pub fn with_observer<P: Observer<ReadEvent>>(self, observer: P) -> Reader<'g, P>;

    /// Read one sequence; `None` if it is empty.
    pub fn read(&self, sequence: &str) -> Option<Token>;

    /// Read an unordered set of sequences. The order of reading is
    /// unspecified; result `i` is the token of `sequences[i]` (`None` if
    /// empty). Equal sequences get the same token.
    pub fn read_set<S: AsRef<str>>(&self, sequences: &[S]) -> Vec<Option<Token>>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadEvent {
    /// `read_set` only, first: the chars of every sequence, by index.
    Set { chars: Vec<usize> },
    /// A sequence starts (index 0 for `read`).
    Sequence { index: usize, chars: usize },
    /// A committed step of sequence `index`; `step.root` is the chars read
    /// of it so far.
    Step { index: usize, step: Step },
    /// Sequence `index` is read and committed (`None`: empty).
    Done { index: usize, token: Option<Token> },
}
```

Implementation:

```rust
pub fn read_set<S: AsRef<str>>(&self, sequences: &[S]) -> Vec<Option<Token>> {
    let chars = sequences.iter().map(|s| s.as_ref().chars().count()).collect();
    observe!(self.observer, ReadEvent::Set { chars });
    sequences.iter().enumerate().map(|(index, s)| self.read_indexed(index, s.as_ref())).collect()
}

fn read_indexed(&self, index: usize, sequence: &str) -> Option<Token> {
    observe!(self.observer, ReadEvent::Sequence { index, chars: sequence.chars().count() });
    let token = read_steps(self.graph, sequence.chars(), |view| {
        observe!(self.observer, ReadEvent::Step { index, step: view.step });
    });
    observe!(self.observer, ReadEvent::Done { index, token });
    token
}
```

- The reader loop (`read_steps`) is not changed.
- `read(graph, chars)` stays as the minimal call (benches, tests).
- `read_observed` and `read_traced` are removed. Their callers use a
  `Recorder`: `context-read/src/tests/observed.rs`,
  `tests/reader_behavior.rs` (`trace_scenario`, `trace_input`),
  `src/bin/read_scaling.rs`, `benches/*.rs`, and
  `context-daemon/src/ops/read.rs` (C1).
- `Cargo.toml`: dependency `context-telemetry`. README: the API section
  shows `Reader`, `read_set` and an observer.

## 3. Tests (`context-read/src/tests/reader.rs`, `tests/reader_behavior.rs`)

| Test | Checks |
|------|--------|
| `read_set_matches_the_oracle_in_any_order` | For every v3 scenario with ≥ 2 inputs (`load_positioned`): `read_set` in the given order, reversed and rotated by one gives a graph with `diff(&fixture.graph, &graph.to_interchange())` empty, `validate()` ok and `validate_retention(tokens)` ok. Review item Q3 if another order fails. |
| `read_set_returns_tokens_by_input_index` | `["abc", "", "ab", "abc"]` → `[Some(t), None, Some(u), Some(t)]` with `text(t) == "abc"`, `text(u) == "ab"` |
| `an_observer_does_not_change_the_graph` | the same set with `NoObserver` and with a `Recorder` gives equal interchange |
| `events_frame_each_sequence` | `Set` first; per index exactly one `Sequence`, then its `Step`s, then `Done`; `step.root` non-decreasing within a sequence and equal to `chars` at the last step; empty sequences have no `Step` |
| `reader_read_equals_read` | `Reader::read(s)` and `read(graph, s.chars())` give equal graphs and tokens |

All run on fixture-sized inputs (unit time budget, 500 ms).
