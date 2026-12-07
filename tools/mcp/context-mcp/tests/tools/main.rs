//! In-process tests: an rmcp client talks to the server over a duplex pipe.

mod budget;
mod files;
mod harness;
mod lifecycle;
mod progress;
mod read_search;

use std::{
    fs,
    sync::{
        Arc,
        Mutex,
    },
    time::Duration,
};

use context_api::{
    DaemonMode,
    Request,
    command::DRY_RUN_REMOVED,
    Session,
    SessionConfig,
};
use context_mcp::{
    ContextServer,
    McpConfig,
};
use rmcp::{
    ClientHandler,
    Peer,
    RoleClient,
    ServiceExt,
    model::{
        CallToolRequestParams,
        ClientRequest,
        ProgressNotificationParam,
        ProgressToken,
        ServerResult,
    },
    service::{
        NotificationContext,
        PeerRequestOptions,
        RunningService,
    },
};
use serde_json::{
    Value,
    json,
};
use tokio::io::{
    AsyncBufReadExt,
    AsyncWriteExt,
    BufReader,
    DuplexStream,
    Lines,
    ReadHalf,
    WriteHalf,
};

use harness::*;
