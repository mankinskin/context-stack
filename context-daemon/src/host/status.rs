//! The `status` view of graphs.

use super::{
    Host,
    Inner,
    state::{
        State,
        holder_of,
        millis,
    },
};
use context_api::control::{
    GraphStatus,
    LeaseInfo,
    QueueEntry,
    WaitReason,
};

impl Host {
    /// Per graph: loaded, leases, idle time, the running write and the
    /// queue with estimates.
    pub fn graph_status(&self) -> Vec<GraphStatus> {
        self.inner.graph_status()
    }
}

impl Inner {
    fn graph_status(&self) -> Vec<GraphStatus> {
        let mut graphs = {
            let mut state = self.lock();
            let now = self.clock.now();
            self.sweep(&mut state, now);
            let timing = state.timing.clone();
            let State {
                tenants, graphs, ..
            } = &mut *state;
            graphs
                .values_mut()
                .map(|graph| {
                    let file_size = graph.key.file_size();
                    let leases = graph
                        .leases
                        .iter()
                        .filter_map(|(id, lease)| {
                            let tenant = tenants.get(id)?;
                            let idle = now.saturating_duration_since(lease.last_used);
                            let expires = lease.expires_in(now, &timing);
                            Some(LeaseInfo {
                                public_id: tenant.public_id.clone(),
                                name: tenant.name.clone(),
                                mode: lease.mode,
                                pinned: lease.pinned,
                                idle_ms: millis(idle),
                                expires_in_ms: expires.map(millis),
                            })
                        })
                        .collect();
                    let running = graph.writer.and_then(|writer| {
                        let run = graph.running.iter().find(|run| run.id == writer)?;
                        Some(holder_of(tenants, run.tenant, run.request))
                    });
                    let queue = graph
                        .queue
                        .iter()
                        .map(|ticket| {
                            let pending = ticket.pending.clone();
                            QueueEntry {
                                position: pending.as_ref().map_or(0, |p| p.position),
                                reason: pending.as_ref().map_or(WaitReason::WriterQueue, |p| p.reason),
                                waiter: holder_of(tenants, ticket.tenant, ticket.request),
                                eta_ms: pending.and_then(|p| p.eta).map(millis),
                                since: ticket.since,
                            }
                        })
                        .collect();
                    (graph.key.clone(), GraphStatus {
                        graph: graph.name().to_string(),
                        loaded: graph.loaded,
                        file_size,
                        vertex_count: None,
                        leases,
                        idle_ms: millis(now.saturating_duration_since(graph.last_used)),
                        running,
                        queue,
                    })
                })
                .collect::<Vec<_>>()
        };
        for (key, status) in &mut graphs {
            status.vertex_count = self.session.open_vertex_count(&key.location);
            status.loaded = status.vertex_count.is_some();
            status.leases.sort_by(|a, b| a.public_id.cmp(&b.public_id));
        }
        let mut graphs: Vec<GraphStatus> = graphs.into_iter().map(|(_, status)| status).collect();
        graphs.sort_by(|a, b| a.graph.cmp(&b.graph));
        graphs
    }
}
