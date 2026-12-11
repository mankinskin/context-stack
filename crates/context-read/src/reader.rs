//! The reader: sequences into a graph, reporting through `tracing` only.

use context_telemetry::emit;
use context_trace::{
    Token,
    positioned::PositionedGraphRef,
};

use crate::{
    read::read_steps_then,
    signals::{
        ReadSequence,
        ReadSet,
        emit_done,
        emit_step,
    },
};

/// Reads sequences into a graph.
pub struct Reader<'g> {
    graph: &'g PositionedGraphRef,
}

impl<'g> Reader<'g> {
    pub fn new(graph: &'g PositionedGraphRef) -> Self {
        Self { graph }
    }

    /// Read one sequence; `None` if it is empty. Runs in span
    /// `sequence{sequence: 0, chars}`.
    pub fn read(
        &self,
        sequence: &str,
    ) -> Option<Token> {
        self.read_indexed(0, sequence)
    }

    /// Read an unordered set. The order of reading is unspecified; result
    /// `i` is the token of `sequences[i]` (`None` if it is empty) and equal
    /// sequences get the same token. Runs in span `read_set{sequences, chars}`.
    pub fn read_set<S: AsRef<str>>(
        &self,
        sequences: &[S],
    ) -> Vec<Option<Token>> {
        let chars: usize = sequences
            .iter()
            .map(|sequence| sequence.as_ref().chars().count())
            .sum();
        let _set = tracing::debug_span!("read_set", sequences = sequences.len(), chars).entered();
        emit!(ReadSet {
            sequences: sequences.len(),
            chars,
        });
        sequences
            .iter()
            .enumerate()
            .map(|(index, sequence)| self.read_indexed(index, sequence.as_ref()))
            .collect()
    }

    fn read_indexed(
        &self,
        index: usize,
        sequence: &str,
    ) -> Option<Token> {
        let chars = sequence.chars().count();
        let _span = tracing::debug_span!("sequence", sequence = index, chars).entered();
        emit!(ReadSequence {
            sequence: index,
            chars,
        });
        // `read.done` is emitted under the graph's write lock: a query that
        // sees the root of the sequence can already see it as finished.
        read_steps_then(
            self.graph,
            sequence.chars(),
            |view| emit_step(index, &view.step),
            |token| emit_done(index, token),
        )
    }
}
