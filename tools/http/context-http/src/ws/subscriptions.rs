//! What a WebSocket subscribed to: topics per graph and the filter of the
//! `trace` topic.

use std::{
    collections::{
        HashMap,
        HashSet,
    },
    sync::{
        Arc,
        Mutex,
    },
};

use context_api::{
    types::logs::TraceRecord,
    Event,
    Topic,
};

pub(super) type Subscriptions = Arc<Mutex<HashMap<String, Subscription>>>;

/// The `trace` filters of a subscribe message.
#[derive(Default)]
pub(super) struct TraceFilter {
    /// Only the spans and events with one of these names (all if empty);
    /// `enter`, `exit` and `span_close` records have no name and pass.
    pub(super) names: Vec<String>,
}

#[derive(Default)]
pub(super) struct Subscription {
    topics: HashSet<Topic>,
    trace: TraceFilter,
}

impl Subscription {
    pub(super) fn add(
        &mut self,
        topics: &[Topic],
        trace: TraceFilter,
    ) {
        self.topics.extend(topics.iter().copied());
        if topics.contains(&Topic::Trace) {
            self.trace = trace;
        }
    }

    pub(super) fn traces(&self) -> bool {
        self.topics.contains(&Topic::Trace)
    }

    pub(super) fn admits(
        &self,
        event: &Event,
    ) -> bool {
        let Some(topic) = event.topic().filter(|topic| self.topics.contains(topic)) else {
            return false;
        };
        let Event::Trace { record, .. } = event else { return topic != Topic::Trace };
        let name = match record {
            TraceRecord::SpanNew { name, .. } | TraceRecord::Event { name, .. } => Some(name),
            _ => None,
        };
        self.trace.names.is_empty() || name.is_none_or(|name| self.trace.names.contains(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trace(record: TraceRecord) -> Event {
        Event::Trace { graph: "g".into(), request: None, trace: 1, record }
    }

    fn named(name: &str) -> TraceRecord {
        TraceRecord::Event {
            v: 1,
            at: String::new(),
            span: Some(1),
            name: name.into(),
            target: "context::read".into(),
            level: "TRACE".into(),
            file: None,
            line: None,
            fields: serde_json::Value::Null,
        }
    }

    #[test]
    fn trace_filters_select_names() {
        let mut subscription = Subscription::default();
        subscription.add(&[Topic::Saved], TraceFilter::default());
        assert!(!subscription.traces() && !subscription.admits(&trace(named("read.step"))));
        subscription.add(&[Topic::Trace], TraceFilter { names: vec!["read.step".into()] });
        assert!(subscription.traces());
        assert!(subscription.admits(&trace(named("read.step"))));
        assert!(!subscription.admits(&trace(named("search.match"))));
        assert!(subscription.admits(&trace(TraceRecord::Enter { v: 1, at: String::new(), span: 1 })));
        assert!(subscription.admits(&Event::Saved { graph: "g".into(), generation: 1 }));
    }
}
