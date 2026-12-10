//! Decode read and request signals into the legacy read progress event (until
//! E3) and the stages the work tracker follows.
//!
//! The reader reports every step; the legacy event cadence is kept here:
//! [`Pacing`] throttles the steps of an input to one event per
//! [`EVENT_INTERVAL`].

use std::time::{
    Duration,
    Instant,
};

use context_api::event::{
    Event,
    ReadPhase,
};
use context_read::{
    ReadDone,
    ReadSequence,
    ReadSet,
    ReadStep,
};
use context_telemetry::{
    Record,
    Signal,
};

use crate::{
    signals::{
        RequestCreated,
        RequestSaving,
    },
    work::ReadEvent,
};

/// Minimum time between two progress events of one input (besides its
/// start and end).
const EVENT_INTERVAL: Duration = Duration::from_millis(100);

/// Throttles the chars of one request: a start at the beginning of every
/// non-empty input, then events when chars advanced and
/// [`EVENT_INTERVAL`] passed, and always at the input's end.
#[derive(Default)]
struct Pacing {
    /// Chars of the finished inputs.
    done: usize,
    /// Total, and chars and time of the last event, of the current input.
    current: Option<(usize, usize, Instant)>,
}

impl Pacing {
    fn begin(
        &mut self,
        total: usize,
        now: Instant,
    ) {
        self.current = Some((total, 0, now));
    }

    /// The request's chars done, if the step is due.
    fn step(
        &mut self,
        chars: usize,
        now: Instant,
    ) -> Option<usize> {
        let (total, last_chars, last_time) = self.current.as_mut()?;
        let due = (chars == *total && *last_chars != chars)
            || (chars > *last_chars && now.duration_since(*last_time) >= EVENT_INTERVAL);
        if !due {
            return None;
        }
        (*last_chars, *last_time) = (chars, now);
        Some(self.done + chars)
    }

    /// The current input is read completely: reports its end if not yet.
    fn finish(
        &mut self,
        now: Instant,
    ) -> Option<usize> {
        let total = self.current?.0;
        let end = self.step(total, now);
        self.done += total;
        self.current = None;
        end
    }
}

/// Decodes the signals of a read request into [`ReadEvent`]s.
pub(crate) struct ReadFeed {
    items: Vec<(String, usize)>,
    pacing: Pacing,
}

impl ReadFeed {
    /// `items` are the labels and chars of the request's sequences.
    pub(crate) fn new(items: Vec<(String, usize)>) -> Self {
        Self {
            items,
            pacing: Pacing::default(),
        }
    }

    pub(crate) fn decode(
        &mut self,
        record: &Record,
        now: Instant,
    ) -> Option<ReadEvent> {
        match record.name {
            RequestCreated::NAME => RequestCreated::decode(record).map(|_| ReadEvent::Created),
            RequestSaving::NAME => RequestSaving::decode(record).map(|_| ReadEvent::Saving),
            ReadSet::NAME => ReadSet::decode(record).map(|_| ReadEvent::Items { items: self.items.clone() }),
            ReadSequence::NAME => {
                let sequence = ReadSequence::decode(record).filter(|sequence| sequence.chars > 0)?;
                self.pacing.begin(sequence.chars, now);
                Some(ReadEvent::Item { index: sequence.sequence })
            },
            ReadStep::NAME => {
                let step = ReadStep::decode(record)?;
                self.pacing.step(step.root, now).map(|done| ReadEvent::Chars { done })
            },
            ReadDone::NAME => {
                ReadDone::decode(record)?;
                self.pacing.finish(now).map(|done| ReadEvent::Chars { done })
            },
            _ => None,
        }
    }
}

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

    pub(crate) fn update(&mut self, signal: &ReadEvent) -> Option<Event> {
        match signal {
            ReadEvent::Created => None,
            ReadEvent::Items { items } => {
                self.items = items.clone();
                self.total = items.iter().map(|(_, chars)| chars).sum();
                None
            }
            ReadEvent::Item { index } => {
                self.index = *index;
                self.item_start = self.done;
                Some(self.event(*index, 0, self.item_start, ReadPhase::Reading))
            }
            ReadEvent::Chars { done } => {
                self.done = *done;
                Some(self.event(
                    self.index,
                    done - self.item_start,
                    *done,
                    ReadPhase::Reading,
                ))
            }
            ReadEvent::Saving => {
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

#[cfg(test)]
mod tests {
    use context_api::input::Sequence;
    use context_trace::positioned::PositionedGraphRef;

    use super::*;
    use crate::store::file::GraphMeta;

    #[test]
    fn progress_is_throttled() {
        let ms = Duration::from_millis;
        let t = Instant::now();
        let mut pacing = Pacing::default();
        pacing.begin(10, t);
        let steps = [(2, 50), (3, 100), (5, 199), (6, 200), (6, 400), (10, 401), (10, 600)];
        let due: Vec<_> = steps.iter().map(|&(chars, at)| pacing.step(chars, t + ms(at))).collect();
        assert_eq!(due, [None, Some(3), None, Some(6), None, Some(10), None]);
        assert_eq!(pacing.finish(t + ms(600)), None);
        // the next input starts after the 10 chars done; its end is reported
        // even when no step was due
        pacing.begin(15, t + ms(600));
        assert_eq!(pacing.step(7, t + ms(601)), None);
        assert_eq!(pacing.finish(t + ms(602)), Some(25));
    }

    #[test]
    fn the_feed_counts_chars_not_bytes_and_skips_empty_sequences() {
        let span = context_telemetry::test::span("feed");
        let sequences = [("u", "äöü€ä"), ("e", ""), ("v", "ğx")]
            .map(|(label, text)| Sequence { label: label.into(), text: text.into() })
            .to_vec();
        let items: Vec<_> = sequences.iter().map(|s| (s.label.clone(), s.text.chars().count())).collect();
        crate::ops::read::read(&PositionedGraphRef::default(), &mut GraphMeta::new("g"), sequences, false);
        let now = Instant::now();
        let mut feed = ReadFeed::new(items.clone());
        let events: Vec<_> = span.recorder().records().iter().filter_map(|record| feed.decode(record, now)).collect();
        assert_eq!(
            events,
            [
                ReadEvent::Items { items },
                ReadEvent::Item { index: 0 },
                ReadEvent::Chars { done: 5 },
                ReadEvent::Item { index: 2 },
                ReadEvent::Chars { done: 7 },
            ]
        );
    }
}
