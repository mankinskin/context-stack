//! `context-cli daemon token …`: per-client tokens of the store daemon,
//! through its socket.

use context_api::{
    Control,
    ControlReply,
    Secret,
    TokenEntry,
    TokenPermission,
};

use crate::args::{
    TokenCommand,
    TokenPermissionArg,
};

/// The control of a token command.
pub fn control(command: &TokenCommand) -> Control {
    match command {
        TokenCommand::Issue {
            name,
            permissions,
            value,
        } => Control::TokenIssue {
            name: name.clone(),
            permissions: permissions
                .iter()
                .map(|permission| match permission {
                    TokenPermissionArg::Query => TokenPermission::Query,
                    TokenPermissionArg::Write => TokenPermission::Write,
                    TokenPermissionArg::Delete => TokenPermission::Delete,
                })
                .collect(),
            token: value.as_deref().map(Secret::new),
        },
        TokenCommand::Revoke { name } => Control::TokenRevoke { name: name.clone() },
        TokenCommand::List => Control::TokenList {},
    }
}

pub fn permissions(entry: &TokenEntry) -> String {
    let names: Vec<&str> = entry
        .permissions
        .iter()
        .map(|permission| match permission {
            TokenPermission::Query => "query",
            TokenPermission::Write => "write",
            TokenPermission::Delete => "delete",
        })
        .collect();
    names.join(",")
}

/// Print a token reply; `false` for a reply of another control.
pub fn print_reply(reply: &ControlReply) -> bool {
    match reply {
        ControlReply::TokenIssued { name, token } => {
            eprintln!("token '{name}' issued; its value is shown only now");
            println!("{}", token.expose());
        },
        ControlReply::TokenRevoked { name } => println!("token '{name}' revoked"),
        ControlReply::Tokens { tokens } => {
            for entry in tokens {
                println!("{}\t{}", entry.name, permissions(entry));
            }
        },
        _ => return false,
    }
    true
}
