//! The maximal trace: every event and span notification as a trace/v1 line.

use std::{
    io::Write,
    sync::Mutex,
};

use tracing::{
    Event,
    Subscriber,
    span::{
        Attributes,
        Id,
    },
};
use tracing_subscriber::{
    Layer,
    layer::Context,
    registry::LookupSpan,
};

use super::envelope::Encoder;
use crate::{
    Record,
    RecordKind,
    fields::FieldVisitor,
};

struct Output {
    out: Box<dyn Write + Send>,
    encoder: Encoder,
}

/// An unfiltered layer writing one line per notification. Span ids are the
/// dispatcher's, which reuses them: they identify a span only while it lives.
pub struct TraceLayer {
    output: Mutex<Output>,
    enter_exit: bool,
}

impl TraceLayer {
    pub fn new(
        out: impl Write + Send + 'static,
        enter_exit: bool,
    ) -> Self {
        Self {
            output: Mutex::new(Output {
                out: Box::new(out),
                encoder: Encoder::new(),
            }),
            enter_exit,
        }
    }

    fn write(
        &self,
        record: &Record,
    ) {
        let mut output = self.output.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let skipped = !self.enter_exit && matches!(record.kind, RecordKind::Enter | RecordKind::Exit);
        if skipped {
            output.encoder.observe(record);
            return;
        }
        let mut line = output.encoder.encode(record).to_string();
        line.push('\n');
        // A trace that cannot be written must not take the process down.
        let _ = output.out.write_all(line.as_bytes());
    }

    fn lifecycle<S>(
        &self,
        kind: RecordKind,
        id: &Id,
        cx: &Context<'_, S>,
        visit: impl FnOnce(&mut FieldVisitor),
    ) where
        S: Subscriber + for<'a> LookupSpan<'a>,
    {
        let Some(span) = cx.span(id) else { return };
        let mut record = Record::new(kind, span.metadata(), Some(id.into_u64()));
        record.parent = span.parent().map(|parent| parent.id().into_u64());
        let mut visitor = FieldVisitor::default();
        visit(&mut visitor);
        record.fields = visitor.0;
        self.write(&record);
    }
}

impl<S> Layer<S> for TraceLayer
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_new_span(
        &self,
        attrs: &Attributes<'_>,
        id: &Id,
        cx: Context<'_, S>,
    ) {
        self.lifecycle(RecordKind::SpanNew, id, &cx, |visitor| attrs.record(visitor));
    }

    fn on_enter(
        &self,
        id: &Id,
        cx: Context<'_, S>,
    ) {
        self.lifecycle(RecordKind::Enter, id, &cx, |_| {});
    }

    fn on_exit(
        &self,
        id: &Id,
        cx: Context<'_, S>,
    ) {
        self.lifecycle(RecordKind::Exit, id, &cx, |_| {});
    }

    fn on_close(
        &self,
        id: Id,
        cx: Context<'_, S>,
    ) {
        self.lifecycle(RecordKind::SpanClose, &id, &cx, |_| {});
    }

    fn on_event(
        &self,
        event: &Event<'_>,
        cx: Context<'_, S>,
    ) {
        let span = cx.event_span(event).map(|span| span.id().into_u64());
        let mut record = Record::new(RecordKind::Event, event.metadata(), span);
        let mut visitor = FieldVisitor::default();
        event.record(&mut visitor);
        record.fields = visitor.0;
        self.write(&record);
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io,
        sync::{
            Arc,
            Mutex,
        },
    };

    use tracing::{
        debug_span,
        dispatcher,
        info,
        trace,
    };
    use tracing_subscriber::layer::SubscriberExt;

    use serde_json::Value;

    use super::*;

    #[derive(Clone, Default)]
    struct Buffer(Arc<Mutex<Vec<u8>>>);

    impl io::Write for Buffer {
        fn write(
            &mut self,
            buf: &[u8],
        ) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn lines(buffer: &Buffer) -> Vec<Value> {
        let bytes = buffer.0.lock().unwrap().clone();
        String::from_utf8(bytes)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn run(enter_exit: bool) -> Vec<Value> {
        let buffer = Buffer::default();
        let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(TraceLayer::new(buffer.clone(), enter_exit)));
        dispatcher::with_default(&dispatch, || {
            let outer = debug_span!("outer", n = 1_u64);
            outer.in_scope(|| {
                debug_span!("inner", name = "x").in_scope(|| trace!(target: "any::target", flag = true, "deep"));
                info!("shallow");
            });
        });
        lines(&buffer)
    }

    #[test]
    fn writes_lifecycle_and_events_with_parent_ids() {
        let lines = run(true);
        let kinds: Vec<_> = lines.iter().map(|line| line["rec"].as_str().unwrap()).collect();
        assert_eq!(
            kinds,
            ["span_new", "enter", "span_new", "enter", "event", "exit", "span_close", "event", "exit", "span_close"],
        );
        let outer = lines[0]["span"].as_u64().unwrap();
        let inner = lines[2]["span"].as_u64().unwrap();
        assert_eq!(lines[0]["parent"], Value::Null);
        assert_eq!(lines[0]["fields"]["n"], 1);
        assert_eq!(lines[2]["parent"], outer);
        assert_eq!(lines[2]["fields"]["name"], "x");
        let deep = &lines[4];
        assert_eq!((deep["span"].as_u64(), deep["target"].as_str(), deep["level"].as_str()), (Some(inner), Some("any::target"), Some("TRACE")));
        assert_eq!(deep["fields"]["flag"], true);
        assert_eq!(deep["fields"]["message"], "deep");
        assert_eq!(lines[7]["span"], outer);
        assert_eq!(lines[6]["span"], inner);
    }

    #[test]
    fn enter_exit_lines_can_be_left_out() {
        let kinds: Vec<_> = run(false).iter().map(|line| line["rec"].as_str().unwrap().to_owned()).collect();
        assert_eq!(kinds, ["span_new", "span_new", "event", "span_close", "event", "span_close"]);
    }

    #[test]
    fn a_closed_span_reports_busy_and_idle_time() {
        let lines = run(true);
        let close = lines.iter().find(|line| line["rec"] == "span_close").unwrap();
        assert!(close["busy_ns"].as_u64().unwrap() > 0);
        assert!(close["idle_ns"].is_u64());
        assert_eq!((lines[0]["v"].as_u64(), lines[0]["rec"].as_str()), (Some(1), Some("span_new")));
    }
}
