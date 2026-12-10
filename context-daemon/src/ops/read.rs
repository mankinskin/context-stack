//! Read sequences into a graph (the only mutation): the mapping between the
//! protocol and the reader's `read_set`.

use context_api::{
    input::Sequence,
    types::{
        InputRecord,
        ReadInputReport,
        StepInfo,
        StepKind,
    },
};
use context_format::native::now;
use context_read::{
    ReadStep,
    Reader,
    Step,
    StepKind as ReadStepKind,
};
use context_render::text;
use context_telemetry::{
    Interest,
    record_current,
};
use context_trace::positioned::PositionedGraphRef;

use context_format::native::GraphMeta;

pub(crate) struct ReadOutcome {
    pub inputs: Vec<ReadInputReport>,
    pub skipped: Vec<String>,
}

fn step_info(step: &Step) -> StepInfo {
    StepInfo {
        kind: match step.kind {
            ReadStepKind::Unknown => StepKind::Unknown,
            ReadStepKind::Forward(width) => StepKind::Forward { width },
            ReadStepKind::Expansion { postfix, expansion } =>
                StepKind::Expansion { postfix, expansion },
        },
        root_width: step.root,
        dissolved: step.dissolved,
        discarded: step.discarded,
        stabilized: step.stabilized,
    }
}

/// Read `sequences` into `graph`, appending to the input log in `meta`.
///
/// Runs inside the request span: progress, request traces and live viewers
/// are sinks on it, attached by the host.
pub(crate) fn read(
    graph: &PositionedGraphRef,
    meta: &mut GraphMeta,
    sequences: Vec<Sequence>,
    steps: bool,
) -> ReadOutcome {
    let recorder = steps.then(|| record_current(Interest::signal::<ReadStep>()));
    let texts: Vec<&str> = sequences.iter().map(|sequence| sequence.text.as_str()).collect();
    let tokens = Reader::new(graph).read_set(&texts);
    let recorded = recorder.map(|recorder| recorder.signals::<ReadStep>());
    let mut inputs = Vec::new();
    let mut skipped = Vec::new();
    for (index, (Sequence { label, text }, token)) in sequences.into_iter().zip(tokens).enumerate() {
        let Some(token) = token else {
            skipped.push(label);
            continue;
        };
        let id = meta.inputs.len() as u32;
        meta.inputs.push(InputRecord {
            id,
            label: label.clone(),
            token: token.index.0,
            width: token.width.0,
            read_at: now(),
            vertex: None,
        });
        inputs.push(ReadInputReport {
            id,
            label,
            token: text::token_info(&graph.read(), token.index, text::DEFAULT_LABEL_WIDTH),
            chars: text.chars().count(),
            steps: recorded.as_ref().map(|recorded| {
                recorded
                    .iter()
                    .filter(|step| step.sequence == index)
                    .map(|step| step_info(&step.step()))
                    .collect()
            }),
        });
    }
    ReadOutcome { inputs, skipped }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_sequences_are_skipped_and_steps_follow_their_sequence() {
        let _span = context_telemetry::test::span("read");
        let graph = PositionedGraphRef::default();
        let mut meta = GraphMeta::new("g");
        let sequences = [("u", "äöü€ä"), ("e", ""), ("v", "ğx")]
            .map(|(label, text)| Sequence { label: label.into(), text: text.into() })
            .to_vec();
        let outcome = read(&graph, &mut meta, sequences, true);
        assert_eq!(outcome.skipped, ["e"]);
        assert_eq!(meta.inputs.len(), 2);
        let chars: Vec<_> = outcome.inputs.iter().map(|input| input.chars).collect();
        assert_eq!(chars, [5, 2]);
        for input in &outcome.inputs {
            let steps = input.steps.as_ref().unwrap();
            assert_eq!(steps.last().unwrap().root_width, input.chars);
        }
    }
}
