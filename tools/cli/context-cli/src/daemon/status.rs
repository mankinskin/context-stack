use std::time::Duration;

use context_api::{
    Control,
    ControlReply,
    DaemonMode,
    DaemonSave,
    DaemonStatus,
    connect::daemon_running,
    daemon::socket_path,
    display::duration_text,
    holder_text,
};

use super::{
    connect,
    describe,
    failed,
    format,
    lease_mode,
    print_reply,
};
use crate::{
    args::{
        Cli,
        OutArgs,
        OutputFormat,
    },
    error::EXIT_OK,
};

pub(super) fn status(
    cli: &Cli,
    out: &OutArgs,
) -> u8 {
    let format = format(cli, out.format);
    if !daemon_running(&cli.store).unwrap_or(false) {
        let socket = socket_path(&cli.store).ok();
        match format {
            OutputFormat::Json => println!(
                "{}",
                serde_json::json!({
                    "running": false,
                    "store": cli.store,
                    "socket": socket,
                })
            ),
            OutputFormat::Text => {
                println!("running: false");
                println!("store: {}", cli.store.display());
                if let Some(socket) = socket {
                    println!("socket: {}", socket.display());
                }
            },
        }
        return EXIT_OK;
    }
    let connection = match connect(cli, DaemonMode::Connect, format, |options| {
        options.accept_other_protocol = true;
    }) {
        Ok(connection) => connection,
        Err(code) => return code,
    };
    match connection.control(Control::Status {}) {
        Ok(ControlReply::Status { status }) => {
            match format {
                OutputFormat::Json => println!(
                    "{}",
                    serde_json::json!({ "running": true, "status": status })
                ),
                OutputFormat::Text => println!("{}", status_text(&status)),
            }
            EXIT_OK
        },
        Ok(other) => print_reply(format, other, describe),
        Err(error) => failed(error, format),
    }
}

/// The text of `daemon status` (and the shell's `:status` on the daemon).
pub fn status_text(status: &DaemonStatus) -> String {
    let daemon = &status.daemon;
    let mut lines = vec![
        "running: true".to_string(),
        format!(
            "daemon: pid {}, version {} (protocol {}), up {}",
            daemon.pid,
            daemon.version,
            daemon.protocol,
            duration_text(Duration::from_millis(status.uptime_ms))
        ),
        format!("socket: {}", status.socket),
        format!(
            "settings: save {}, graph-idle {}, idle-exit {}",
            match status.settings.save {
                DaemonSave::OnRead => "on-read",
                DaemonSave::Interval => "interval",
                DaemonSave::Manual => "manual",
            },
            duration_text(Duration::from_millis(status.settings.graph_idle_ms)),
            duration_text(Duration::from_millis(status.settings.idle_exit_ms))
        ),
    ];
    if daemon.binary_replaced {
        lines.push("binary: replaced since the daemon started; restart it with `daemon stop`".to_string());
    }
    if !status.listeners.is_empty() {
        let addrs: Vec<&str> = status.listeners.iter().map(|listener| listener.addr.as_str()).collect();
        lines.push(format!("listeners: {}", addrs.join(", ")));
    }
    lines.push(format!("tenants: {}", status.tenants.len()));
    for tenant in &status.tenants {
        // Tenants without a process (`/v1/mcp` sessions) have pid 0.
        let pid = match tenant.pid {
            0 => String::new(),
            pid => format!("pid {pid}, "),
        };
        lines.push(format!(
            "  {} ({}), {pid}{}, idle {}",
            holder_text(&context_api::WaitHolder {
                tenant: Some(tenant.name.clone()),
                kind: Some(tenant.kind),
                ..Default::default()
            }),
            tenant.public_id,
            if tenant.channel_open {
                "channel open"
            } else {
                "no channel"
            },
            duration_text(Duration::from_millis(tenant.idle_ms))
        ));
    }
    lines.push(format!("graphs: {}", status.graphs.len()));
    for graph in &status.graphs {
        let vertices = graph
            .vertex_count
            .map(|count| format!(", {count} vertices"))
            .unwrap_or_default();
        lines.push(format!(
            "  {}: {}, {} bytes{vertices}, idle {}",
            graph.graph,
            if graph.loaded { "loaded" } else { "not loaded" },
            graph.file_size,
            duration_text(Duration::from_millis(graph.idle_ms))
        ));
        for lease in &graph.leases {
            lines.push(format!(
                "    lease {} by {} ({}){}",
                lease_mode(lease.mode),
                lease.name,
                lease.public_id,
                if lease.pinned { ", pinned" } else { "" }
            ));
        }
        if let Some(running) = &graph.running {
            lines.push(format!("    running: {}", holder_text(running)));
        }
        for entry in &graph.queue {
            let eta = entry
                .eta_ms
                .map(|ms| format!(" ({} left)", duration_text(Duration::from_millis(ms))))
                .unwrap_or_default();
            lines.push(format!(
                "    queued {}: {}{eta}",
                entry.position,
                holder_text(&entry.waiter)
            ));
        }
    }
    if let Some(error) = &status.exit_error {
        lines.push(format!("exit failed: {}", error.message));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status_with_tenant(pid: u32) -> DaemonStatus {
        serde_json::from_value(serde_json::json!({
            "daemon": { "version": "1", "protocol": 1, "pid": 7, "started_at": 0 },
            "uptime_ms": 0,
            "socket": "s",
            "settings": { "graph_idle_ms": 0, "idle_exit_ms": 0, "save": "manual" },
            "listeners": [],
            "tenants": [{
                "public_id": "t1",
                "name": "laptop:Visual Studio Code",
                "kind": "mcp-http",
                "pid": pid,
                "channel_open": true,
                "idle_ms": 0,
            }],
            "tokens": [],
            "graphs": [],
        }))
        .unwrap()
    }

    fn tenant_line(pid: u32) -> String {
        let text = status_text(&status_with_tenant(pid));
        text.lines().find(|line| line.contains("(t1)")).unwrap().to_string()
    }

    #[test]
    fn tenant_lines_omit_pid_0() {
        let line = tenant_line(0);
        assert_eq!(line, "  mcp-http:laptop:Visual Studio Code (t1), channel open, idle 0.0s", "{line}");
        assert!(!line.contains("pid"), "{line}");
        assert!(tenant_line(42).contains(", pid 42, "));
    }
}
