//! `context-cli daemon token …`: per-client tokens of the store daemon,
//! through its socket.

use std::path::Path;

use context_api::{
    daemon::socket_path,
    Control,
    ControlReply,
    ErrorResponse,
    Secret,
    TokenEntry,
    TokenPermission,
};

use crate::{
    args::{
        DaemonCommand,
        TokenCommand,
        TokenPermissionArg,
    },
    daemon,
};

pub fn run(
    store: &Path,
    command: &DaemonCommand,
) -> u8 {
    let DaemonCommand::Token(command) = command;
    let control = match command {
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
    };
    daemon::init_logging("warn");
    daemon::block_on(async {
        let socket = socket_path(store).map_err(|err| describe(&ErrorResponse::from(&err)))?;
        let reply = context_http::admin::call(&socket, control)
            .await
            .map_err(|error| describe(&error))?;
        print_reply(&reply);
        Ok::<(), String>(())
    })
}

/// The message of an error and its hints.
fn describe(error: &ErrorResponse) -> String {
    let mut text = error.message.clone();
    for hint in error.hint.iter().chain(&error.hints) {
        text.push_str("\n  hint: ");
        text.push_str(hint);
    }
    text
}

fn permissions(entry: &TokenEntry) -> String {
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

fn print_reply(reply: &ControlReply) {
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
        other => println!("{other:?}"),
    }
}
