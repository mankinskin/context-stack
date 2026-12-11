//! trace/v1: the JSON line of a [`Record`] (see 08_TRACES.md §2).

use std::{
    collections::HashMap,
    time::{
        Duration,
        SystemTime,
        UNIX_EPOCH,
    },
};

use serde_json::{
    Map,
    Value,
    json,
};
use tracing::Span;

use crate::{
    Fields,
    Record,
    RecordKind,
};

pub const VERSION: u64 = 1;

/// `2026-12-09T21:55:39.310123Z`, microsecond precision, UTC.
pub fn format_time(at: SystemTime) -> String {
    let since = at.duration_since(UNIX_EPOCH).unwrap_or_default();
    let (days, secs) = (since.as_secs() / 86_400, since.as_secs() % 86_400);
    // Civil date from days since 1970-01-01 (Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:06}Z",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60,
        since.subsec_micros(),
    )
}

/// `header` and `footer` lines of a request trace: `fields` after the
/// common `v`, `at` and `rec`.
pub fn bookend(
    rec: &str,
    at: SystemTime,
    fields: Value,
) -> Value {
    let mut line = Map::new();
    line.insert("v".into(), VERSION.into());
    line.insert("at".into(), format_time(at).into());
    line.insert("rec".into(), rec.into());
    if let Value::Object(fields) = fields {
        line.extend(fields);
    }
    Value::Object(line)
}

#[derive(Default)]
struct Timing {
    created: Option<SystemTime>,
    entered: Option<SystemTime>,
    busy: Duration,
}

/// Turns the records of one trace into trace/v1 lines, in order. It follows
/// the spans to report `busy_ns` and `idle_ns` at their close.
#[derive(Default)]
pub struct Encoder {
    spans: HashMap<u64, Timing>,
    /// Sequential ids instead of the dispatcher's, which it reuses after a
    /// span closes; `ids` maps the live ones.
    renumber: Option<(u64, HashMap<u64, u64>)>,
}

impl Encoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Span ids are unique within the output.
    pub fn renumbering() -> Self {
        Self {
            renumber: Some((0, HashMap::new())),
            ..Self::default()
        }
    }

    /// The `span_new` line of a span the encoder could not observe because
    /// its sinks attached afterwards (a request span); sinks of one span
    /// pass the same `at` to write the same line.
    pub fn opening(
        &mut self,
        span: &Span,
        fields: Fields,
        at: SystemTime,
    ) -> Option<Value> {
        let (meta, id) = (span.metadata()?, span.id()?);
        let mut record = Record::new(RecordKind::SpanNew, meta, Some(id.into_u64()));
        record.fields = fields;
        record.at = at;
        Some(self.encode(&record))
    }

    /// Follow `record` without encoding it.
    pub fn observe(
        &mut self,
        record: &Record,
    ) {
        let Some(id) = record.span.filter(|_| record.kind != RecordKind::Event) else { return };
        let timing = self.spans.entry(id).or_default();
        match record.kind {
            RecordKind::SpanNew => {
                *timing = Timing {
                    created: Some(record.at),
                    ..Timing::default()
                };
                if let Some((last, ids)) = &mut self.renumber {
                    *last += 1;
                    ids.insert(id, *last);
                }
            },
            RecordKind::Enter => timing.entered = Some(record.at),
            RecordKind::Exit => {
                if let Some(entered) = timing.entered.take() {
                    timing.busy += record.at.duration_since(entered).unwrap_or_default();
                }
            },
            RecordKind::SpanClose | RecordKind::Event => {},
        }
    }

    fn id(
        &self,
        id: Option<u64>,
    ) -> Option<u64> {
        match &self.renumber {
            Some((_, ids)) => ids.get(&id?).copied(),
            None => id,
        }
    }

    /// The line of `record`, a JSON object.
    pub fn encode(
        &mut self,
        record: &Record,
    ) -> Value {
        self.observe(record);
        let mut line = Map::new();
        line.insert("v".into(), VERSION.into());
        line.insert("at".into(), format_time(record.at).into());
        let rec = match record.kind {
            RecordKind::SpanNew => "span_new",
            RecordKind::Enter => "enter",
            RecordKind::Exit => "exit",
            RecordKind::SpanClose => "span_close",
            RecordKind::Event => "event",
        };
        line.insert("rec".into(), rec.into());
        if let Some(span) = self.id(record.span) {
            line.insert("span".into(), span.into());
        }
        let described = matches!(record.kind, RecordKind::SpanNew | RecordKind::Event);
        if described {
            if let Some(parent) = self.id(record.parent) {
                line.insert("parent".into(), parent.into());
            }
            line.insert("name".into(), record.name.into());
            line.insert("target".into(), record.target.into());
            line.insert("level".into(), record.level.as_str().into());
        }
        match record.kind {
            RecordKind::SpanNew => {
                if let Some(thread) = &record.thread {
                    line.insert("thread".into(), thread.as_ref().into());
                }
            },
            RecordKind::Event => {
                if let Some(file) = record.file {
                    line.insert("file".into(), file.into());
                }
                if let Some(at) = record.line {
                    line.insert("line".into(), at.into());
                }
            },
            RecordKind::SpanClose => {
                let timing = record.span.and_then(|id| self.spans.remove(&id)).unwrap_or_default();
                let total = timing.created.and_then(|created| record.at.duration_since(created).ok());
                let total = total.unwrap_or_default();
                let idle = total.saturating_sub(timing.busy);
                line.insert("busy_ns".into(), (timing.busy.as_nanos() as u64).into());
                line.insert("idle_ns".into(), (idle.as_nanos() as u64).into());
            },
            RecordKind::Enter | RecordKind::Exit => {},
        }
        if described {
            line.insert("fields".into(), json!(record.fields));
        }
        Value::Object(line)
    }
}
