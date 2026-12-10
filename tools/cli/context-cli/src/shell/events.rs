use std::{
    collections::HashSet,
    sync::{
        Mutex,
        atomic::{
            AtomicBool,
            Ordering,
        },
    },
};

use context_api::{
    Event,
    util::sync::lock,
};

/// State shared with event callbacks (other threads).
pub(super) struct Shared {
    /// Prints a message line (above the prompt on a terminal).
    pub(super) printer: Mutex<Box<dyn FnMut(String) + Send>>,
    /// Print change events of other clients.
    pub(super) events: AtomicBool,
    pub(super) own: Mutex<OwnChanges>,
}

/// What this shell changed, to tell its own events from other clients'.
#[derive(Default)]
pub(super) struct OwnChanges {
    /// Graph of the running mutating command: its events are ours.
    pub(super) busy: Option<String>,
    pub(super) inputs: HashSet<(String, u32)>,
    pub(super) generations: HashSet<(String, u64)>,
}

impl Shared {
    fn print(
        &self,
        message: String,
    ) {
        (lock(&self.printer))(message);
    }

    /// Handle an event of the remote subscription.
    pub(super) fn on_event(
        &self,
        event: Event,
    ) {
        let own = lock(&self.own);
        match &event {
            // Not subscribed: progress is observed per request.
            Event::ReadProgress { .. } | Event::Progress { .. } | Event::Trace { .. } => return,
            Event::GraphChanged {
                graph,
                generation,
                new_inputs,
                ..
            } => {
                let ours = own.busy.as_deref() == Some(graph.as_str())
                    || own.generations.contains(&(graph.clone(), *generation))
                    || new_inputs.iter().any(|input| {
                        own.inputs.contains(&(graph.clone(), *input))
                    });
                if ours {
                    return;
                }
            },
            Event::Saved { graph, generation } => {
                if own.busy.as_deref() == Some(graph.as_str())
                    || own.generations.contains(&(graph.clone(), *generation))
                {
                    return;
                }
            },
            Event::Lagged { .. } => {},
            // Wait rendering comes with the daemon connection.
            Event::Wait { .. }
            | Event::WaitEnd { .. }
            | Event::GraphBusy { .. }
            | Event::Unknown => return,
        }
        drop(own);
        if self.events.load(Ordering::SeqCst) {
            self.print(event_line(&event));
        }
    }
}

/// One line describing an event.
fn event_line(event: &Event) -> String {
    match event {
        Event::GraphChanged {
            graph,
            generation,
            vertex_count,
            new_inputs,
        } => format!(
            "[event] graph_changed {graph}: generation {generation}, {vertex_count} vertices, new inputs {new_inputs:?}"
        ),
        Event::Saved { graph, generation } =>
            format!("[event] saved {graph}: generation {generation}"),
        Event::Lagged { skipped } =>
            format!("[event] lagged: {skipped} events skipped"),
        Event::ReadProgress {
            graph,
            input,
            chars,
            total,
            ..
        } => format!(
            "[event] read_progress {graph}: input {input}, {chars}/{total} chars"
        ),
        Event::Wait { graph, .. } => format!("[event] wait {graph}"),
        Event::WaitEnd { graph, .. } => format!("[event] wait_end {graph}"),
        Event::GraphBusy { graph, .. } => format!("[event] graph_busy {graph}"),
        Event::Progress { graph, .. } => format!("[event] progress {graph}"),
        Event::Trace { graph, .. } => format!("[event] trace {graph}"),
        Event::Unknown => "[event] unknown".into(),
    }
}
