//! Which graph access a request requires.

use context_api::command::Command;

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
