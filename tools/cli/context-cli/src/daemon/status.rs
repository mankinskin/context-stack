use std::time::Duration;

use context_api::{
    Control,
    ControlReply,
    DaemonMode,
    DaemonSave,
    DaemonStatus,
    connect::daemon_running,
    daemon::socket_path,
    holder_text,
    util::time::approx,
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

/// `5m 02s` for status lines.
fn duration(ms: u64) -> String {
    approx(Duration::from_millis(ms)).trim_start_matches('~').to_string()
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
            duration(status.uptime_ms)
        ),
        format!("socket: {}", status.socket),
        format!(
            "settings: save {}, graph-idle {}, idle-exit {}",
            match status.settings.save {
                DaemonSave::OnRead => "on-read",
                DaemonSave::Interval => "interval",
                DaemonSave::Manual => "manual",
            },
            duration(status.settings.graph_idle_ms),
            duration(status.settings.idle_exit_ms)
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
        lines.push(format!(
            "  {} ({}), pid {}, {}, idle {}",
            holder_text(&context_api::WaitHolder {
                tenant: Some(tenant.name.clone()),
                kind: Some(tenant.kind),
                ..Default::default()
            }),
            tenant.public_id,
            tenant.pid,
            if tenant.channel_open {
                "channel open"
            } else {
                "no channel"
            },
            duration(tenant.idle_ms)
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
            duration(graph.idle_ms)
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
                .map(|ms| format!(" ({} left)", approx(Duration::from_millis(ms))))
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
