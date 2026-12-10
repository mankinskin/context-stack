//! The request-trace sink: the maximal trace of one request as a trace/v1 file.

use std::{
    collections::BTreeSet,
    fs::OpenOptions,
    io::{
        self,
        BufWriter,
        Write,
    },
    path::Path,
    sync::{
        Arc,
        Mutex,
    },
    time::SystemTime,
};

use serde_json::{
    Value,
    json,
};
use tracing::Span;

use super::{
    envelope::{
        Encoder,
        bookend,
    },
    rotate::private_dir,
};
use crate::{
    Fields,
    Record,
    RecordKind,
    Sink,
};

/// Targets `context::<group>` that `list_logs` reports as present.
const GROUPS: [&str; 4] = ["read", "search", "insert", "graph"];

struct State {
    out: Option<BufWriter<std::fs::File>>,
    encoder: Encoder,
    records: u64,
    groups: BTreeSet<&'static str>,
}

impl State {
    fn write(
        &mut self,
        line: &Value,
    ) {
        let Some(out) = &mut self.out else { return };
        let mut text = line.to_string();
        text.push('\n');
        if out.write_all(text.as_bytes()).is_err() {
            // A trace that cannot be written stops; the request goes on.
            self.out = None;
        } else {
            self.records += 1;
        }
    }
}

/// Attach it to a request span with `attach`, call [`finish`](Self::finish)
/// once the span is closed. Span ids in the file are sequential from 1.
pub struct RequestTrace {
    state: Mutex<State>,
}

impl RequestTrace {
    /// Create the new file `path` (mode `0600`, its directory `0700`) with
    /// `header` (the fields of the `header` record) and the opening of
    /// `span`, which the sink cannot observe since it attaches afterwards.
    pub fn create(
        path: &Path,
        span: &Span,
        header: Value,
        fields: Fields,
    ) -> io::Result<Arc<Self>> {
        if let Some(dir) = path.parent() {
            private_dir(dir)?;
        }
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut state = State {
            out: Some(BufWriter::new(options.open(path)?)),
            encoder: Encoder::renumbering(),
            records: 0,
            groups: BTreeSet::new(),
        };
        state.write(&bookend("header", SystemTime::now(), header));
        if let (Some(meta), Some(id)) = (span.metadata(), span.id()) {
            let mut record = Record::new(RecordKind::SpanNew, meta, Some(id.into_u64()));
            record.fields = fields;
            let line = state.encoder.encode(&record);
            state.write(&line);
        }
        Ok(Arc::new(Self { state: Mutex::new(state) }))
    }

    /// Write the `footer` (`fields` plus `records`, the number of lines, and
    /// `groups`, the signal groups present) and flush. Later records are dropped.
    pub fn finish(
        &self,
        footer: Value,
    ) -> io::Result<()> {
        let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut line = bookend("footer", SystemTime::now(), footer);
        line["records"] = (state.records + 1).into();
        line["groups"] = json!(state.groups);
        state.write(&line);
        match state.out.take() {
            Some(mut out) => out.flush(),
            None => Err(io::Error::other("the request trace could not be written")),
        }
    }
}

impl Sink for RequestTrace {
    fn record(
        &self,
        record: &Record,
    ) {
        let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.out.is_none() {
            return;
        }
        if record.kind == RecordKind::Event
            && let Some(group) = GROUPS.iter().find(|group| {
                record
                    .target
                    .strip_prefix("context::")
                    .is_some_and(|rest| rest.split("::").next() == Some(**group))
            })
        {
            state.groups.insert(group);
        }
        let line = state.encoder.encode(record);
        state.write(&line);
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tracing::{
        debug_span,
        dispatcher,
        info,
        trace,
    };
    use tracing_subscriber::layer::SubscriberExt;

    use super::*;
    use crate::{
        Interest,
        SinkLayer,
        attach,
    };

    fn lines(path: &Path) -> Vec<Value> {
        fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn a_request_trace_holds_its_subtree_between_header_and_footer() {
        let dir = std::env::temp_dir().join(format!("request-trace-{}", std::process::id()));
        let path = dir.join("a.jsonl");
        let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(SinkLayer::new()));
        dispatcher::with_default(&dispatch, || {
            let sibling = debug_span!("sibling");
            let request = debug_span!("request", command = "read");
            let fields = Fields::from([("command", crate::Field::Str("read".into()))]);
            let trace = RequestTrace::create(&path, &request, json!({"graph": "g"}), fields).unwrap();
            attach(&request, Interest::all(), trace.clone()).unwrap();
            sibling.in_scope(|| info!(target: "context::search", "not mine"));
            request.in_scope(|| {
                // The second span reuses the id of the first once that is closed.
                debug_span!("first").in_scope(|| trace!(target: "context::read", "one"));
                debug_span!("second").in_scope(|| trace!(target: "context::graph", "two"));
            });
            drop(request);
            trace.finish(json!({"outcome": "ok", "ms": 3})).unwrap();
        });
        let lines = lines(&path);
        let recs: Vec<_> = lines.iter().map(|line| line["rec"].as_str().unwrap()).collect();
        assert_eq!(&recs[..2], ["header", "span_new"]);
        assert_eq!(recs.last(), Some(&"footer"));
        assert!(lines.iter().all(|line| line["v"] == 1 && line["at"].as_str().is_some_and(|at| at.ends_with('Z'))));
        assert_eq!(lines[1]["span"], 1);
        assert_eq!(lines[1]["fields"]["command"], "read");
        let created: Vec<_> = lines.iter().filter(|line| line["rec"] == "span_new").map(|line| line["span"].as_u64().unwrap()).collect();
        assert_eq!(created, [1, 2, 3]);
        assert!(lines.iter().filter(|line| line["rec"] == "event").all(|line| line["span"] != 1));
        let footer = lines.last().unwrap();
        assert_eq!(footer["records"], lines.len());
        assert_eq!(footer["groups"], json!(["graph", "read"]));
        assert_eq!(footer["outcome"], "ok");
        fs::remove_dir_all(dir).unwrap();
    }
}
