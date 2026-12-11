//! The connection state of a [`DaemonClient`].

use std::{
    collections::BTreeSet,
    time::Instant,
};

use context_api::{
    Connection,
    ErrorResponse,
};

#[derive(Default)]
pub(super) struct State {
    pub(super) connection: Option<Connection>,
    /// A request found the daemon unreachable: connect again before the
    /// next one.
    pub(super) stale: bool,
    /// Counts connections, so that only a failure of the current one makes
    /// it stale.
    pub(super) generation: u64,
    /// The last failed attempt (spaced in mode `start`).
    pub(super) failed: Option<(Instant, ErrorResponse)>,
    /// Graphs this server used: released when it ends.
    pub(super) leased: BTreeSet<String>,
    pub(super) notes: Vec<String>,
}

impl State {
    /// The connection if the next call can use it: not marked stale and
    /// its event channel intact.
    pub(super) fn live(&self) -> Option<&Connection> {
        self.connection
            .as_ref()
            .filter(|connection| !self.stale && connection.channel_lost().is_none())
    }
}
