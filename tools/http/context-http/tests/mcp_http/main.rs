//! MCP over streamable HTTP at `/v1/mcp` (plan `20261201_PLAN_CONTEXT_DAEMON.md`
//! §8, D7): sessions as `mcp-http` tenants of the store daemon, on its socket
//! and on a public listener with per-client tokens.

#![cfg(unix)]

mod auth;
mod harness;
mod limits;
mod raw;
mod sessions;
mod tenants;
mod tools;

use std::{
    path::PathBuf,
    sync::{
        Arc,
        Mutex,
    },
    time::{
        Duration,
        Instant,
    },
};

use context_api::{
    testing::{
        private_store,
        tenant_names,
        tenants_of_kind,
        lease_count,
    },
    DaemonMode,
};
use context_daemon::HostTiming;
use context_http::{
    Daemon,
    DaemonConfig,
    Error,
};
use context_mcp::{
    ContextServer,
    McpConfig,
};
use http_body_util::{
    BodyExt,
    Full,
};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use reqwest::StatusCode;
use rmcp::{
    model::{
        CallToolRequestParams,
        ProgressNotificationParam,
    },
    service::NotificationContext,
    transport::{
        streamable_http_client::StreamableHttpClientTransportConfig,
        StreamableHttpClientTransport,
        UnixSocketHttpClient,
    },
    ClientHandler,
    RoleClient,
    ServiceExt,
};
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

use harness::*;
use raw::*;

const WAIT: Duration = Duration::from_secs(60);
