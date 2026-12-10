//! Pace and deliver the legacy read progress event (until E3).
//!
//! The reader reports every step; the legacy event cadence is kept here:
//! [`Pacing`] throttles the steps of an input to one event per
//! [`EVENT_INTERVAL`].

use std::{
    sync::Mutex,
    time::{
        Duration,
        Instant,
    },
};

use context_api::{
    command::{
        Command,
        Request,
    },
    event::{
        Event,
        ReadPhase,
    },
    progress::plan_read,
    util::sync::lock,
};
use context_telemetry::{
    Record,
    Signal,
    Sink,
};

use super::{
    request::RequestRun,
    state::Channels,
    delivery::{
        EventChannel,
        GraphChanged,
        Observer,
        send,
    },
};
use crate::work::Event as WorkEvent;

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

pub(super) struct LegacyProgress {
    state: Mutex<ReadProgress>,
    deferred_end: Mutex<Option<Event>>,
    on_event: Option<Observer>,
    channels: Option<Channels>,
    host_events: Option<EventChannel>,
}

impl LegacyProgress {
    pub(super) fn new(
        run: &RequestRun<'_>,
        request: &Request,
        channels: Option<Channels>,
        host_events: Option<EventChannel>,
    ) -> Self {
        let items = match &request.command {
            Command::Read { inputs, split, .. } | Command::Create { inputs, split, .. } =>
                plan_read(inputs, *split)
                    .map(|plan| plan.inputs.into_iter().map(|input| (input.label, input.chars)).collect())
                    .unwrap_or_default(),
            _ => Vec::new(),
        };
        Self {
            state: Mutex::new(ReadProgress::new(run.key.location.name.clone(), request.id, items)),
            deferred_end: Mutex::default(),
            on_event: run.opts.on_event.clone(),
            channels,
            host_events,
        }
    }
    pub(super) fn flush(&self) {
        let end = lock(&self.deferred_end).take();
        if let Some(end) = end {
            self.deliver(&end);
        }
    }

    fn deliver(
        &self,
        event: &Event,
    ) {
        if let Some(sink) = &self.on_event {
            send(sink, event);
        } else if let Some(channels) = &self.channels {
            let sinks: Vec<_> = lock(channels).values().cloned().collect();
            for sink in sinks {
                sink.push(event);
            }
        }
        if let Some(sink) = &self.host_events {
            sink.push(event);
        }
    }
}

impl Sink for LegacyProgress {
    fn record(
        &self,
        record: &Record,
    ) {
        if record.name == GraphChanged::NAME {
            self.flush();
            return;
        }
        let Some(signal) = WorkEvent::decode(record) else { return };
        let event = lock(&self.state).update(signal, Instant::now());
        if matches!(signal, WorkEvent::ItemEnd { .. }) {
            // read.done is emitted while the committed graph is write-locked.
            if event.is_some() {
                *lock(&self.deferred_end) = event;
            }
            return;
        }
        self.flush();
        if let Some(event) = event {
            self.deliver(&event);
        }
    }
}

struct ReadProgress {
    graph: String,
    request: Option<u64>,
    planned: Vec<(String, usize)>,
    items: Vec<(String, usize)>,
    pacing: Pacing,
    total: usize,
    index: usize,
    item_start: usize,
    done: usize,
}

impl ReadProgress {
    fn new(
        graph: String,
        request: Option<u64>,
        planned: Vec<(String, usize)>,
    ) -> Self {
        Self {
            graph,
            request,
            planned,
            items: Vec::new(),
            pacing: Pacing::default(),
            total: 0,
            index: 0,
            item_start: 0,
            done: 0,
        }
    }

    fn update(
        &mut self,
        signal: WorkEvent,
        now: Instant,
    ) -> Option<Event> {
        match signal {
            WorkEvent::Set { .. } => {
                self.items.clone_from(&self.planned);
                self.total = self.items.iter().map(|(_, chars)| chars).sum();
                None
            }
            WorkEvent::ItemStart { index, chars } if chars > 0 => {
                self.pacing.begin(chars, now);
                self.index = index;
                self.item_start = self.done;
                Some(self.event(index, 0, self.item_start, ReadPhase::Reading))
            }
            WorkEvent::Chars { done, .. } => {
                let done = self.pacing.step(done, now)?;
                Some(self.credit(done))
            },
            WorkEvent::ItemEnd { .. } => {
                let done = self.pacing.finish(now)?;
                Some(self.credit(done))
            },
            WorkEvent::Saving => {
                let index = self.items.len().saturating_sub(1);
                let chars = self.items.last().map_or(0, |(_, chars)| *chars);
                Some(self.event(index, chars, self.total, ReadPhase::Saving))
            }
            _ => None,
        }
    }

    fn credit(&mut self, done: usize) -> Event {
        self.done = done;
        self.event(self.index, done - self.item_start, done, ReadPhase::Reading)
    }

    fn event(
        &self,
        input: usize,
        chars: usize,
        done: usize,
        phase: ReadPhase,
    ) -> Event {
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
        let mut progress = ReadProgress::new("g".into(), None, items);
        let events: Vec<_> = span.recorder().records().iter()
            .filter_map(WorkEvent::decode)
            .filter_map(|signal| progress.update(signal, now))
            .filter_map(|event| match event {
                Event::ReadProgress { input, chars, request_chars, .. } => Some((input, chars, request_chars)),
                _ => None,
            })
            .collect();
        assert_eq!(
            events,
            [
                (0, 0, Some(0)),
                (0, 5, Some(5)),
                (2, 0, Some(5)),
                (2, 2, Some(7)),
            ]
        );
    }
}
