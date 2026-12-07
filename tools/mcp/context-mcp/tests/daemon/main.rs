//! `context-mcp` as a client of the store daemon (daemon plan task D5, §8):
//! the real binary on stdio, driven by a raw JSON-RPC client, against a
//! `context-http` daemon that it starts next to itself.

#![cfg(unix)]

mod harness;
mod progress;
mod shared;
mod start;
mod stdio_end;

use std::{
    collections::VecDeque,
    fs,
    io::{
        BufRead,
        BufReader,
        Write,
    },
    path::{
        Path,
        PathBuf,
    },
    process::{
        Child,
        ChildStdin,
        Stdio,
    },
    sync::{
        Once,
        mpsc::{
            Receiver,
            channel,
        },
    },
    time::{
        Duration,
        Instant,
    },
};

use context_api::{
    ConnectOptions,
    Control,
    DaemonMode,
    TenantKind,
    connect::daemon_running,
    daemon::{
        LOCK_FILE,
        LOG_FILE,
        SOCKET_FILE,
    },
    testing::{
        ensure_binary,
        private_tempdir,
        words,
    },
};
use serde_json::{
    Value,
    json,
};


use harness::*;
