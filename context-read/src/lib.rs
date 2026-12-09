#![deny(clippy::disallowed_methods)]

mod expand;
mod forward;
mod read;
mod reader;
mod root;
mod segment;
mod signals;
/// The overlay stage of a read and its commit (staging plan §3.6, §4).
pub mod stage;
pub use read::{
    Commit,
    Step,
    StepKind,
    read,
};
pub use reader::Reader;
pub use signals::{
    OptionalIndex,
    ReadDone,
    ReadSequence,
    ReadSet,
    ReadStep,
};


#[cfg(test)]
mod tests {
    mod reader;
    mod stage;
    mod steps;

    use std::collections::BTreeMap;

    use context_trace::{
        Token,
        positioned::{
            PositionedGraphRef,
            fixtures::fixture_graphs,
        },
    };

    /// The v3 fixture graph `name` and its vertex names.
    pub(crate) fn fixture(name: &str) -> (PositionedGraphRef, BTreeMap<String, Token>) {
        let fixture = fixture_graphs()
            .into_iter()
            .find(|fixture| fixture.name == name)
            .unwrap_or_else(|| panic!("no fixture {}", name));
        (PositionedGraphRef::new(fixture.graph), fixture.names)
    }
}
