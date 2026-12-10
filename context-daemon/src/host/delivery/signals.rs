use context_api::{
    control::WaitHolder,
    event::{
        Amount,
        Blocked,
        Event,
        ItemProgress,
        ProgressPhase,
        ProgressUnit,
    },
};
use context_telemetry::signals;

signals! {
    #[signal(name = "request.progress", target = "context::request", level = DEBUG)]
    #[derive(Clone, Debug)]
    pub(crate) struct RequestProgressEvent {
        #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
        pub revision: u64,
        #[cfg_attr(feature = "ts-gen", ts(type = "number", optional))]
        pub request_id: Option<u64>,
        pub graph: String,
        pub phase: String,
        #[cfg_attr(feature = "ts-gen", ts(type = "number", optional))]
        pub done: Option<u64>,
        #[cfg_attr(feature = "ts-gen", ts(type = "number", optional))]
        pub total: Option<u64>,
        #[cfg_attr(feature = "ts-gen", ts(optional))]
        pub unit: Option<String>,
        #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
        pub elapsed_ms: u64,
        #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
        pub remaining_ms: u64,
        #[cfg_attr(feature = "ts-gen", ts(optional))]
        pub item_index: Option<usize>,
        #[cfg_attr(feature = "ts-gen", ts(optional))]
        pub item_count: Option<usize>,
        #[cfg_attr(feature = "ts-gen", ts(optional))]
        pub item_label: Option<String>,
        #[cfg_attr(feature = "ts-gen", ts(optional))]
        pub reason: Option<String>,
        #[cfg_attr(feature = "ts-gen", ts(optional))]
        pub holder: Option<String>,
        #[cfg_attr(feature = "ts-gen", ts(optional))]
        pub position: Option<usize>,
    }

    #[signal(name = "graph.changed", target = "context::delivery", level = DEBUG)]
    #[derive(Clone, Debug)]
    pub(crate) struct GraphChanged {
        pub graph: String,
        #[cfg_attr(feature = "ts-gen", ts(optional))]
        pub path: Option<String>,
        #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
        pub generation: u64,
        pub vertex_count: usize,
        pub new_inputs: String,
    }

    #[signal(name = "graph.saved", target = "context::delivery", level = DEBUG)]
    #[derive(Clone, Debug)]
    pub(crate) struct GraphSaved {
        pub graph: String,
        #[cfg_attr(feature = "ts-gen", ts(optional))]
        pub path: Option<String>,
        #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
        pub generation: u64,
    }

    #[signal(name = "graph.busy", target = "context::delivery", level = DEBUG)]
    #[derive(Clone, Debug)]
    pub(crate) struct GraphBusy {
        pub graph: String,
        #[cfg_attr(feature = "ts-gen", ts(optional))]
        pub path: Option<String>,
        #[cfg_attr(feature = "ts-gen", ts(type = "number", optional))]
        pub except: Option<u64>,
        pub holder: String,
        #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
        pub eta_ms: u64,
    }

    #[signal(name = "request.legacy_event", target = "context::delivery", level = DEBUG)]
    #[derive(Clone, Debug)]
    pub(crate) struct LegacyEvent {
        pub event: String,
    }

    #[signal(name = "graph.file_wait", target = "context::delivery", level = DEBUG)]
    #[derive(Clone, Debug)]
    pub(crate) struct FileWait {
        pub graph: String,
        #[cfg_attr(feature = "ts-gen", ts(optional))]
        pub pid: Option<u32>,
        #[cfg_attr(feature = "ts-gen", ts(type = "number"))]
        pub since: u64,
        pub ended: bool,
    }
}

impl RequestProgressEvent {
    pub(super) fn into_event(self) -> Option<Event> {
        let phase = match self.phase.as_str() {
            "blocked" => ProgressPhase::Blocked,
            "loading" => ProgressPhase::Loading,
            "reading" => ProgressPhase::Reading,
            "running" => ProgressPhase::Running,
            "saving" => ProgressPhase::Saving,
            _ => return None,
        };
        let amount = self.done.zip(self.total).zip(self.unit).and_then(|((done, total), unit)| {
            let unit = match unit.as_str() {
                "chars" => ProgressUnit::Chars,
                "bytes" => ProgressUnit::Bytes,
                _ => return None,
            };
            Some(Amount { done, total, unit })
        });
        let item = self.item_index.zip(self.item_count).zip(self.item_label)
            .map(|((index, count), label)| ItemProgress { index, count, label });
        let blocked = self.reason.zip(self.position).and_then(|(reason, position)| {
            Some(Blocked {
                reason: serde_json::from_value(serde_json::Value::String(reason)).ok()?,
                holder: self.holder.as_deref().and_then(decode_holder),
                position,
            })
        });
        Some(Event::Progress {
            request_id: self.request_id,
            graph: self.graph,
            phase,
            elapsed_ms: self.elapsed_ms,
            remaining_ms: self.remaining_ms,
            amount,
            item,
            blocked,
        })
    }
}

pub(super) fn decode_holder(value: &str) -> Option<WaitHolder> {
    serde_json::from_str(value).ok()
}
