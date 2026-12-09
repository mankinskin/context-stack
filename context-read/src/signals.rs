//! Signals of the reader (target `context::read`).

use context_telemetry::{
    Field,
    FieldValue,
    emit,
    signals,
};
use context_trace::Token;
use tracing::field::Value;

use crate::{
    Commit,
    Step,
    StepKind,
};

signals! {
    /// A set of sequences is about to be read.
    #[signal(name = "read.set", target = "context::read", level = DEBUG)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct ReadSet {
        pub sequences: usize,
        pub chars: usize,
    }

    /// One sequence of the set is about to be read.
    #[signal(name = "read.sequence", target = "context::read", level = DEBUG)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct ReadSequence {
        pub sequence: usize,
        pub chars: usize,
    }

    /// One committed and settled reader step; `width` is the number of atoms
    /// it consumed and `root` the width of the root after it.
    #[signal(name = "read.step", target = "context::read", level = TRACE)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct ReadStep {
        pub sequence: usize,
        #[cfg_attr(feature = "ts", ts(type = "string"))]
        pub kind: StepKind,
        #[cfg_attr(feature = "ts", ts(type = "string"))]
        pub commit: Commit,
        pub width: usize,
        pub root: usize,
        pub dissolved: usize,
        pub discarded: usize,
        pub stabilized: usize,
    }

    /// A sequence is read; `token` is its vertex, absent for empty input.
    #[signal(name = "read.done", target = "context::read", level = DEBUG)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct ReadDone {
        pub sequence: usize,
        #[cfg_attr(feature = "ts", ts(type = "number | null"))]
        pub token: OptionalIndex,
        pub width: usize,
    }
}

/// A vertex index that may be absent; encoded as `-1` when absent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OptionalIndex(pub Option<usize>);

impl FieldValue for OptionalIndex {
    fn as_value(&self) -> impl Value + '_ {
        self.0.map_or(-1, |index| index as i64)
    }

    fn parse(field: &Field) -> Option<Self> {
        match field {
            Field::I64(-1) => Some(Self(None)),
            Field::I64(index) => usize::try_from(*index).ok().map(|index| Self(Some(index))),
            _ => None,
        }
    }
}

/// `unknown`, `forward:<width>` or `expansion:<postfix>:<expansion>`.
impl FieldValue for StepKind {
    fn as_value(&self) -> impl Value + '_ {
        match self {
            Self::Unknown => String::from("unknown"),
            Self::Forward(width) => format!("forward:{width}"),
            Self::Expansion { postfix, expansion } => format!("expansion:{postfix}:{expansion}"),
        }
    }

    fn parse(field: &Field) -> Option<Self> {
        let parts: Vec<&str> = field.as_str()?.split(':').collect();
        let number = |index: usize| parts.get(index)?.parse().ok();
        match parts[0] {
            "unknown" if parts.len() == 1 => Some(Self::Unknown),
            "forward" if parts.len() == 2 => Some(Self::Forward(number(1)?)),
            "expansion" if parts.len() == 3 => Some(Self::Expansion {
                postfix: number(1)?,
                expansion: number(2)?,
            }),
            _ => None,
        }
    }
}

impl FieldValue for Commit {
    fn as_value(&self) -> impl Value + '_ {
        match self {
            Self::Adopt => "adopt",
            Self::InPlace => "in_place",
            Self::NewRoot => "new_root",
        }
    }

    fn parse(field: &Field) -> Option<Self> {
        match field.as_str()? {
            "adopt" => Some(Self::Adopt),
            "in_place" => Some(Self::InPlace),
            "new_root" => Some(Self::NewRoot),
            _ => None,
        }
    }
}

impl ReadStep {
    /// The step as the reader reported it.
    pub fn step(&self) -> Step {
        Step {
            kind: self.kind,
            commit: self.commit,
            root: self.root,
            dissolved: self.dissolved,
            discarded: self.discarded,
            stabilized: self.stabilized,
        }
    }
}

pub(crate) fn emit_step(
    sequence: usize,
    step: &Step,
) {
    let width = match step.kind {
        StepKind::Unknown => 1,
        StepKind::Forward(width) => width,
        StepKind::Expansion { postfix, expansion } => expansion - postfix,
    };
    emit!(ReadStep {
        sequence,
        kind: step.kind,
        commit: step.commit,
        width,
        root: step.root,
        dissolved: step.dissolved,
        discarded: step.discarded,
        stabilized: step.stabilized,
    });
}

pub(crate) fn emit_done(
    sequence: usize,
    token: Option<Token>,
) {
    emit!(ReadDone {
        sequence,
        token: OptionalIndex(token.map(|token| token.index.0)),
        width: token.map_or(0, |token| token.width.0),
    });
}
