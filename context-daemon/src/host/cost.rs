//! What requests cost: their access to a graph and the expected work.

use std::time::Duration;

use context_api::{
    command::Command,
    progress::{
        ReadPlan,
        plan_read,
    },
};

/// Load rate assumed before one was measured: 19 MB in 2.2 s.
const DEFAULT_LOAD_BYTES_PER_SEC: f64 = 19_000_000.0 / 2.2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Access {
    Query,
    Write,
    /// `delete` and overwrites: exclusive for the request.
    Exclusive,
    /// An exclusive lease.
    Upgrade,
    Close,
}

impl Access {
    pub(super) fn of(command: &Command) -> Self {
        match command {
            Command::Close { .. } => Access::Close,
            Command::Delete { .. }
            | Command::New {
                overwrite: true, ..
            }
            | Command::Create {
                overwrite: true, ..
            }
            | Command::Import {
                overwrite: true, ..
            } => Access::Exclusive,
            command if command.is_mutation() => Access::Write,
            _ => Access::Query,
        }
    }

    pub(super) fn exclusive(self) -> bool {
        matches!(self, Access::Exclusive | Access::Upgrade | Access::Close)
    }
}

/// Expected cost of a write, for estimates.
#[derive(Debug, Clone, Copy)]
pub(super) enum Cost {
    Zero,
    /// Chars to read.
    Chars(usize),
    /// Saving the graph file.
    Save,
    Unknown,
}

impl Cost {
    pub(super) fn of(command: &Command) -> (Self, Option<ReadPlan>) {
        match command {
            Command::Read { inputs, split, .. } | Command::Create { inputs, split, .. } => {
                let plan = plan_read(inputs, *split);
                let cost = plan.as_ref().map_or(Cost::Unknown, |plan| Cost::Chars(plan.total_chars()));
                (cost, plan)
            },
            Command::Save { .. } => (Cost::Save, None),
            Command::New { .. } | Command::Delete { .. } => (Cost::Zero, None),
            _ => (Cost::Unknown, None),
        }
    }

    pub(super) fn estimate(
        self,
        rates: &Rates,
        read_rate: Option<f64>,
        file_size: u64,
    ) -> Option<Duration> {
        let seconds = match self {
            Cost::Zero => 0.0,
            Cost::Chars(chars) => chars as f64 / read_rate?,
            Cost::Save => file_size as f64 / rates.save?,
            Cost::Unknown => return None,
        };
        Some(Duration::from_secs_f64(seconds))
    }
}

/// Measured rates of a graph (kept across unloads).
#[derive(Debug, Clone, Copy)]
pub(super) struct Rates {
    /// File bytes per second.
    pub(super) load: f64,
    pub(super) save: Option<f64>,
    /// Chars per second of the last read.
    pub(super) read: Option<f64>,
}

impl Default for Rates {
    fn default() -> Self {
        Self {
            load: DEFAULT_LOAD_BYTES_PER_SEC,
            save: None,
            read: None,
        }
    }
}
