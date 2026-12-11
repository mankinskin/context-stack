//! Reconstruct a positioned graph from a complete, ordered graph trace.

use std::collections::BTreeMap;

use context_telemetry::{
    Record,
    Signal,
};

use super::{
    PositionedGraph,
    committed::table::{
        StoredGraph,
        StoredNode,
    },
};
use crate::signals::{
    GraphAtom,
    GraphChild,
    GraphCommit,
    GraphRemoved,
    GraphStable,
    GraphVertex,
    Space,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GraphSignal {
    Atom(GraphAtom),
    Vertex(GraphVertex),
    Child(GraphChild),
    Removed(GraphRemoved),
    Stable(GraphStable),
    Commit(GraphCommit),
}

impl GraphSignal {
    /// Decode a graph event from a telemetry record. Other records and
    /// malformed graph events both return `None`.
    pub fn decode(record: &Record) -> Option<Self> {
        match record.name {
            GraphAtom::NAME => GraphAtom::decode(record).map(Self::Atom),
            GraphVertex::NAME => GraphVertex::decode(record).map(Self::Vertex),
            GraphChild::NAME => GraphChild::decode(record).map(Self::Child),
            GraphRemoved::NAME => GraphRemoved::decode(record).map(Self::Removed),
            GraphStable::NAME => GraphStable::decode(record).map(Self::Stable),
            GraphCommit::NAME => GraphCommit::decode(record).map(Self::Commit),
            _ => None,
        }
    }
}

/// Apply a single graph's mutation stream from empty storage. The resulting
/// graph preserves vertex slots and covers; runtime keys and generation are
/// not part of the trace. Only committed stages appear in the result.
pub fn replay(signals: impl IntoIterator<Item = GraphSignal>) -> Result<PositionedGraph, String> {
    let mut state = State::default();
    for (step, signal) in signals.into_iter().enumerate() {
        state
            .apply(&signal)
            .map_err(|error| format!("graph signal {step} ({signal:?}): {error}"))?;
    }
    if !state.stage.is_empty()
        || !state.overlay.is_empty()
        || !state.translation.is_empty()
        || state.pending.is_some()
    {
        return Err("graph trace ends with unfinished edits".into());
    }
    let vertices = state
        .committed
        .into_iter()
        .map(|vertex| match vertex.node {
            Node::Atom(value) => Ok(StoredNode::Atom(value)),
            Node::Composite(cover) => Ok(StoredNode::Composite(
                cover
                    .into_iter()
                    .map(|(offset, child)| match child {
                        (Space::Committed, index) => Ok((offset, index)),
                        (Space::Stage, _) => Err("untranslated child"),
                    })
                    .collect::<Result<_, _>>()?,
            )),
        })
        .collect::<Result<Vec<_>, &str>>()?;
    let generation = u64::from(!vertices.is_empty());
    PositionedGraph::try_from(StoredGraph { vertices, generation })
}

type Address = (Space, usize);
type Cover = BTreeMap<usize, Address>;
type Applied = Result<(), &'static str>;

enum Node {
    Atom(char),
    Composite(Cover),
}

struct Vertex {
    node: Node,
    width: usize,
    stable: bool,
}

impl Vertex {
    fn cover(&mut self) -> Result<&mut Cover, &'static str> {
        match &mut self.node {
            Node::Atom(_) => Err("an atom has no children"),
            Node::Composite(cover) => Ok(cover),
        }
    }
}

#[derive(Default)]
struct State {
    committed: Vec<Vertex>,
    stage: Vec<Option<Vertex>>,
    overlay: BTreeMap<usize, Cover>,
    translation: BTreeMap<usize, usize>,
    // The checked create operation links children before publishing the parent.
    pending: Option<(Address, Cover)>,
}

impl State {
    fn apply(
        &mut self,
        signal: &GraphSignal,
    ) -> Applied {
        if !self.translation.is_empty() && !matches!(signal, GraphSignal::Commit(_)) {
            return Err("edit interrupts a stage translation");
        }
        match signal {
            GraphSignal::Atom(atom) => self.atom(atom),
            GraphSignal::Vertex(vertex) => self.create(*vertex),
            GraphSignal::Child(child) => self.child(*child),
            GraphSignal::Removed(removed) => self.remove(*removed),
            GraphSignal::Stable(stable) => {
                let vertex = self
                    .stage
                    .get_mut(stable.index)
                    .and_then(Option::as_mut)
                    .ok_or("unknown staged vertex")?;
                if std::mem::replace(&mut vertex.stable, true) {
                    return Err("vertex is already stable");
                }
                Ok(())
            },
            GraphSignal::Commit(commit) => self.commit(*commit),
        }
    }

    fn vertex(
        &self,
        (space, index): Address,
    ) -> Option<&Vertex> {
        match space {
            Space::Committed => self.committed.get(index),
            Space::Stage => self.stage.get(index)?.as_ref(),
        }
    }

    fn next(
        &self,
        space: Space,
    ) -> usize {
        match space {
            Space::Committed => self.committed.len(),
            Space::Stage => self.stage.len(),
        }
    }

    fn atom(
        &mut self,
        atom: &GraphAtom,
    ) -> Applied {
        if atom.index != self.next(Space::Committed) || self.pending.is_some() {
            return Err("atom does not occupy the next committed slot");
        }
        let mut chars = atom.char.chars();
        let value = chars.next().ok_or("empty atom")?;
        if chars.next().is_some() {
            return Err("atom must be one character");
        }
        self.committed.push(Vertex {
            node: Node::Atom(value),
            width: 1,
            stable: false,
        });
        Ok(())
    }

    fn create(
        &mut self,
        GraphVertex { index, width, space }: GraphVertex,
    ) -> Applied {
        if index != self.next(space) {
            return Err("vertex does not occupy the next slot");
        }
        let (parent, cover) = self.pending.take().ok_or("vertex has no child links")?;
        if parent != (space, index) {
            return Err("pending child links name a different parent");
        }
        let Some((&offset, &child)) = cover.last_key_value() else {
            return Err("vertex has no child links");
        };
        if width != self.end(offset, child)? {
            return Err("vertex width disagrees with its child links");
        }
        let vertex = Vertex {
            node: Node::Composite(cover),
            width,
            stable: false,
        };
        match space {
            Space::Stage => self.stage.push(Some(vertex)),
            Space::Committed => self.committed.push(vertex),
        }
        Ok(())
    }

    fn end(
        &self,
        offset: usize,
        child: Address,
    ) -> Result<usize, &'static str> {
        offset
            .checked_add(self.vertex(child).ok_or("unknown child")?.width)
            .ok_or("child end overflows")
    }

    fn child(
        &mut self,
        edit: GraphChild,
    ) -> Applied {
        let parent = (edit.parent_space, edit.parent);
        let child = (edit.child_space, edit.child);
        if !edit.overlay && (parent.0 == Space::Stage || child.0 == Space::Stage) {
            return Err("stage index in a direct committed edit");
        }
        let end = self.end(edit.offset, child)?;
        let cover = if self.vertex(parent).is_none() {
            let new_space = if edit.overlay { Space::Stage } else { Space::Committed };
            if !edit.linked || parent != (new_space, self.next(new_space)) {
                return Err("unknown parent");
            }
            let (owner, cover) = self.pending.get_or_insert_with(|| (parent, Cover::new()));
            if *owner != parent {
                return Err("a different parent still has pending child links");
            }
            cover
        } else {
            match parent.0 {
                Space::Stage => {
                    let vertex = self.stage[parent.1].as_mut().ok_or("removed parent")?;
                    if edit.linked {
                        vertex.width = vertex.width.max(end);
                    }
                    vertex.cover()?
                },
                Space::Committed => {
                    let vertex = &mut self.committed[parent.1];
                    if end > vertex.width && edit.overlay {
                        return Err("cannot grow a committed vertex in the overlay");
                    }
                    if edit.overlay {
                        let base = vertex.cover()?;
                        self.overlay.entry(parent.1).or_insert_with(|| base.clone())
                    } else {
                        if edit.linked {
                            vertex.width = vertex.width.max(end);
                        }
                        vertex.cover()?
                    }
                },
            }
        };
        if edit.linked {
            if cover.insert(edit.offset, child).is_some() {
                return Err("child offset is already linked");
            }
        } else if cover.remove(&edit.offset) != Some(child) {
            return Err("removed child link did not exist");
        }
        Ok(())
    }

    fn remove(
        &mut self,
        GraphRemoved { index, space }: GraphRemoved,
    ) -> Applied {
        if space != Space::Stage {
            return Err("cannot remove a committed vertex");
        }
        let slot = self.stage.get_mut(index).ok_or("unknown staged vertex")?;
        let mut vertex = slot.take().ok_or("vertex was already removed")?;
        if vertex.stable || !vertex.cover()?.is_empty() {
            return Err("removed vertex is stable or still has children");
        }
        Ok(())
    }

    fn commit(
        &mut self,
        GraphCommit { stage, committed }: GraphCommit,
    ) -> Applied {
        if self.pending.is_some() {
            return Err("commit interrupts vertex creation");
        }
        match (stage, committed) {
            (Some(stage), Some(committed)) => {
                if self.vertex((Space::Stage, stage)).is_none()
                    || committed != self.committed.len() + self.translation.len()
                    || self.translation.insert(stage, committed).is_some()
                {
                    return Err("invalid translation of staged vertex");
                }
                Ok(())
            },
            (None, None) => self.finish_commit(),
            _ => Err("commit needs both indices or neither"),
        }
    }

    fn finish_commit(&mut self) -> Applied {
        let translate = |cover: &mut Cover| -> Applied {
            for (space, index) in cover.values_mut() {
                if *space == Space::Stage {
                    *index = *self.translation.get(index).ok_or("missing child translation")?;
                    *space = Space::Committed;
                }
            }
            Ok(())
        };
        for (index, vertex) in self.stage.drain(..).enumerate() {
            if let Some(mut vertex) = vertex {
                if self.translation.get(&index) != Some(&self.committed.len()) {
                    return Err("missing or out-of-order vertex translation");
                }
                translate(vertex.cover()?)?;
                self.committed.push(vertex);
            }
        }
        for (index, mut cover) in std::mem::take(&mut self.overlay) {
            translate(&mut cover)?;
            self.committed[index].node = Node::Composite(cover);
        }
        self.translation.clear();
        Ok(())
    }
}
