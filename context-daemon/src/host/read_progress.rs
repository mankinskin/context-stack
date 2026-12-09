//! Adapt reader signals to the legacy read progress event.

use context_api::event::{Event, ReadPhase};

use crate::ops::read::ReadSignal;

pub(crate) struct ReadProgress {
    graph: String,
    request: Option<u64>,
    items: Vec<(String, usize)>,
    total: usize,
    index: usize,
    item_start: usize,
    done: usize,
}

impl ReadProgress {
    pub(crate) fn new(graph: String, request: Option<u64>) -> Self {
        Self {
            graph,
            request,
            items: Vec::new(),
            total: 0,
            index: 0,
            item_start: 0,
            done: 0,
        }
    }

    pub(crate) fn update(&mut self, signal: &ReadSignal) -> Option<Event> {
        match signal {
            ReadSignal::Resolving
            | ReadSignal::ResolutionProgress { .. }
            | ReadSignal::Resolved { .. }
            | ReadSignal::Created => None,
            ReadSignal::Items { items } => {
                self.items = items.clone();
                self.total = items.iter().map(|(_, chars)| chars).sum();
                None
            }
            ReadSignal::Item { index } => {
                self.index = *index;
                self.item_start = self.done;
                Some(self.event(*index, 0, self.item_start, ReadPhase::Reading))
            }
            ReadSignal::Chars { done } => {
                self.done = *done;
                Some(self.event(
                    self.index,
                    done - self.item_start,
                    *done,
                    ReadPhase::Reading,
                ))
            }
            ReadSignal::Saving => {
                let index = self.items.len().saturating_sub(1);
                let chars = self.items.last().map_or(0, |(_, chars)| *chars);
                Some(self.event(index, chars, self.total, ReadPhase::Saving))
            }
        }
    }

    fn event(&self, input: usize, chars: usize, done: usize, phase: ReadPhase) -> Event {
        Event::ReadProgress {
            graph: self.graph.clone(),
            request: self.request,
            input,
            chars,
            total: self.items.get(input).map_or(0, |(_, chars)| *chars),
            phase: Some(phase),
            label: self.items.get(input).map(|(label, _)| label.clone()),
            inputs: Some(self.items.len()),
            request_chars: Some(done),
            request_total: Some(self.total),
        }
    }
}
