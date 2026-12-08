//! The store daemon (plan `20261201_PLAN_CONTEXT_DAEMON.md` §8, D3 and
//! D3b): its lock, socket, tenants, controls, events, idle exit and log; the
//! graph locks of the TCP server, which writes no discovery files; and its
//! public listeners with per-client tokens, and `serve`.

#![cfg(unix)]

#[path = "../common/mod.rs"]
mod common;
mod controls;
mod harness;
mod listeners;
mod locks;
mod private_store;
mod security;
mod server;
mod shutdown;
mod tcp;
mod tenants;
mod tokens;

use std::{
    io::BufRead,
    path::{
        Path,
        PathBuf,
    },
    process::{
        Child,
        Command,
        ExitStatus,
        Stdio,
    },
    time::{
        Duration,
        Instant,
    },
};

use common::*;
use context_api::{
    daemon::{
        socket_path_in,
        BinaryIdentity,
        EXIT_ALREADY_RUNNING,
    },
    testing::{
        self,
        chmod,
        graph,
        holders,
        mkdir_private,
        mode,
        tenant,
        terminate,
    },
    util::unix::current_uid,
    ErrorKind,
};
use context_daemon::store::{
    GraphStore,
    OpenMode,
};
use context_http::{
    Daemon,
    DaemonConfig,
    Error,
    SaveArg,
    ServerConfig,
    Serving,
};
use fs2::FileExt;
use futures_util::{
    SinkExt,
    StreamExt,
};
use http_body_util::{
    BodyExt,
    Full,
};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use reqwest::StatusCode;
use serde_json::{
    json,
    Value,
};
use tempfile::TempDir;
use tokio::{
    net::UnixStream,
    sync::oneshot,
    task::JoinHandle,
};
use tokio_tungstenite::{
    tungstenite::{
        client::IntoClientRequest,
        Message,
    },
    WebSocketStream,
};

use harness::*;
use tcp::*;

const WAIT: Duration = Duration::from_secs(60);
