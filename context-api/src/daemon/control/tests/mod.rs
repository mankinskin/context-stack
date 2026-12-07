use serde_json::json;

use super::*;
use crate::{
    error::{
        ApiError,
        ErrorKind,
    },
    event::Event,
};

mod compat;
mod wire;

fn round_trip<T>(value: T)
where
    T: Serialize + for<'de> Deserialize<'de> + PartialEq + std::fmt::Debug,
{
    let text = serde_json::to_string(&value).unwrap();
    let back: T = serde_json::from_str(&text).unwrap();
    assert_eq!(back, value, "{text}");
}

fn holder() -> WaitHolder {
    WaitHolder {
        tenant: Some("chat-2".into()),
        public_id: Some("a1b2".into()),
        kind: Some(TenantKind::McpHttp),
        request: Some(7),
        pid: Some(4711),
    }
}

fn daemon() -> DaemonInfo {
    DaemonInfo {
        version: "0.1.0".into(),
        protocol: PROTOCOL_VERSION,
        pid: 99,
        started_at: 1_800_000_000_000,
        binary_replaced: false,
    }
}

fn settings() -> DaemonSettings {
    DaemonSettings {
        graph_idle_ms: 600_000,
        idle_exit_ms: 900_000,
        save: DaemonSave::Interval,
        save_interval_ms: Some(30_000),
        max_tenants_per_token: Some(64),
    }
}

fn status() -> DaemonStatus {
    DaemonStatus {
        daemon: daemon(),
        uptime_ms: 5,
        socket: "/s/.daemon.sock".into(),
        settings: settings(),
        listeners: vec![ListenerInfo {
            addr: "127.0.0.1:7878".into(),
            cors: vec!["http://localhost:5173".into()],
        }],
        tenants: vec![TenantInfo {
            public_id: "a1b2".into(),
            name: "chat-2".into(),
            kind: TenantKind::Mcp,
            pid: 4711,
            channel_open: true,
            idle_ms: 12,
        }],
        tokens: vec![TokenEntry {
            name: "default".into(),
            permissions: vec![TokenPermission::Query, TokenPermission::Write],
        }],
        graphs: vec![
            GraphStatus {
                graph: "test".into(),
                loaded: true,
                file_size: 19_000_000,
                vertex_count: Some(1200),
                leases: vec![LeaseInfo {
                    public_id: "a1b2".into(),
                    name: "chat-2".into(),
                    mode: LeaseMode::Shared,
                    pinned: true,
                    idle_ms: 3,
                    expires_in_ms: None,
                }],
                idle_ms: 3,
                running: Some(holder()),
                queue: vec![
                    QueueEntry {
                        position: 1,
                        reason: WaitReason::WriterQueue,
                        waiter: holder(),
                        eta_ms: Some(70_000),
                        since: 1,
                    },
                    QueueEntry {
                        position: 2,
                        reason: WaitReason::WriterQueue,
                        waiter: WaitHolder::default(),
                        eta_ms: None,
                        since: 2,
                    },
                ],
            },
            GraphStatus {
                graph: "cold".into(),
                loaded: false,
                file_size: 10,
                vertex_count: None,
                leases: vec![],
                idle_ms: 0,
                running: None,
                queue: vec![],
            },
        ],
        exit_error: None,
    }
}

fn controls() -> Vec<Control> {
    vec![
        Control::Hello {
            name: "chat".into(),
            kind: TenantKind::McpHttp,
            pid: 1,
            protocol: PROTOCOL_VERSION,
        },
        Control::Lease {
            graph: "g".into(),
            mode: LeaseMode::Exclusive,
            wait_ms: Some(500),
            ttl_ms: Some(60_000),
        },
        Control::Lease {
            graph: "g".into(),
            mode: LeaseMode::Shared,
            wait_ms: None,
            ttl_ms: None,
        },
        Control::Release { graph: "g".into() },
        Control::Load { graph: "g".into() },
        Control::Close {
            graph: "g".into(),
            save: false,
            wait_ms: Some(1),
            force: true,
        },
        Control::Status {},
        Control::Shutdown { force: true },
        Control::Configure {
            graph_idle_ms: Some(1),
            idle_exit_ms: Some(2),
            save: Some(DaemonSave::Interval),
            save_interval_ms: Some(5_000),
            max_tenants_per_token: Some(8),
        },
        Control::Configure {
            graph_idle_ms: None,
            idle_exit_ms: None,
            save: None,
            save_interval_ms: None,
            max_tenants_per_token: None,
        },
        Control::Listen {
            addr: "127.0.0.1:0".into(),
            cors: vec!["http://localhost".into()],
        },
        Control::Unlisten {
            addr: "127.0.0.1:0".into(),
        },
        Control::TokenIssue {
            name: "viewer".into(),
            permissions: vec![
                TokenPermission::Query,
                TokenPermission::Write,
                TokenPermission::Delete,
            ],
            token: None,
        },
        Control::TokenIssue {
            name: "default".into(),
            permissions: vec![TokenPermission::Query],
            token: Some(Secret::new("t0ken-in")),
        },
        Control::TokenRevoke {
            name: "viewer".into(),
        },
        Control::TokenList {},
    ]
}

fn replies() -> Vec<ControlReply> {
    vec![
        ControlReply::Hello {
            tenant_secret: Secret::new("s3cret"),
            public_id: "a1b2".into(),
            daemon: daemon(),
        },
        ControlReply::Lease {
            graph: "g".into(),
            mode: LeaseMode::Shared,
            pinned: true,
            ttl_ms: Some(600_000),
            capped: true,
        },
        ControlReply::Released { graph: "g".into() },
        ControlReply::Loaded { graph: "g".into() },
        ControlReply::Closed {
            graph: "g".into(),
            saved: None,
        },
        ControlReply::Status { status: status() },
        ControlReply::ShuttingDown,
        ControlReply::Configured {
            settings: settings(),
        },
        ControlReply::Listening {
            addr: "127.0.0.1:1".into(),
        },
        ControlReply::Unlistened {
            addr: "127.0.0.1:1".into(),
        },
        ControlReply::TokenIssued {
            name: "viewer".into(),
            token: Secret::new("t0ken"),
        },
        ControlReply::TokenRevoked {
            name: "viewer".into(),
        },
        ControlReply::Tokens {
            tokens: vec![TokenEntry {
                name: "viewer".into(),
                permissions: vec![TokenPermission::Delete],
            }],
        },
        ControlReply::Unknown,
    ]
}

fn events() -> Vec<Event> {
    vec![
        Event::Wait {
            request_id: Some(3),
            graph: "g".into(),
            reason: WaitReason::LeaseUpgrade,
            holder: Some(holder()),
            position: 2,
            eta_ms: Some(1500),
            since: 9,
        },
        Event::Wait {
            request_id: None,
            graph: "g".into(),
            reason: WaitReason::FileLock,
            holder: None,
            position: 0,
            eta_ms: None,
            since: 9,
        },
        Event::WaitEnd {
            request_id: Some(3),
            graph: "g".into(),
        },
        Event::GraphBusy {
            graph: "g".into(),
            holder: holder(),
            eta_ms: None,
        },
        Event::GraphBusy {
            graph: "g".into(),
            holder: holder(),
            eta_ms: Some(10),
        },
        Event::Unknown,
    ]
}
