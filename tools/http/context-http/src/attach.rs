//! `serve` on a store whose daemon already runs: no second process. The
//! daemon is asked, through its socket, to open the public listener and to
//! create the token `default` (and to set the save policy when `--save` was
//! given); `serve` stays attached, shows the daemon's log, and on exit
//! closes the listener and revokes the token.

use std::{
    future::Future,
    path::Path,
    time::Duration,
};

use context_api::{
    daemon::{
        log_path,
        socket_path,
    },
    Control,
    ControlReply,
    DaemonSave,
    ErrorKind,
    ErrorResponse,
    Secret,
    TokenPermission,
};
use tokio::io::AsyncWriteExt;

use crate::{
    admin,
    announce,
    args::SaveArg,
    Error,
    ServerConfig,
    DEFAULT_TOKEN,
};

/// How long to wait for a daemon that holds the lock to answer.
const SOCKET_WAIT: Duration = Duration::from_secs(5);
/// How often the attached `serve` copies the daemon's log.
const POLL: Duration = Duration::from_millis(500);

/// The control that creates the token `default` with every permission.
pub(crate) fn default_token(value: &str) -> Control {
    Control::TokenIssue {
        name: DEFAULT_TOKEN.into(),
        permissions: vec![TokenPermission::Query, TokenPermission::Write, TokenPermission::Delete],
        token: Some(Secret::new(value)),
    }
}

fn unexpected(reply: &ControlReply) -> Error {
    Error::Daemon(crate::routes::error(
        ErrorKind::Internal,
        format!("unexpected reply of the daemon: {reply:?}"),
    ))
}

/// Wait for the daemon's socket to answer (the daemon holds the lock a
/// moment before it listens).
async fn wait_for(socket: &Path) -> Result<context_api::DaemonStatus, Error> {
    let deadline = tokio::time::Instant::now() + SOCKET_WAIT;
    loop {
        match admin::call(socket, Control::Status {}).await {
            Ok(ControlReply::Status { status }) => return Ok(status),
            Ok(other) => return Err(unexpected(&other)),
            Err(error) if tokio::time::Instant::now() >= deadline => return Err(Error::Daemon(error)),
            Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    }
}

/// Attach to the running daemon of `config.store_dir` until `shutdown`.
pub(crate) async fn attach(
    config: ServerConfig,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), Error> {
    let store = config.store_dir.canonicalize()?;
    let socket = socket_path(&store).map_err(|err| Error::Daemon(ErrorResponse::from(&err)))?;
    let status = wait_for(&socket).await?;
    tracing::info!(pid = status.daemon.pid, "attaching to the running daemon");

    let call = |control: Control| {
        let socket = socket.clone();
        async move { admin::call(&socket, control).await.map_err(Error::Daemon) }
    };
    if let Some(save) = config.save {
        let (save, save_interval_ms) = match save {
            SaveArg::OnRead => (DaemonSave::OnRead, None),
            SaveArg::Manual => (DaemonSave::Manual, None),
            SaveArg::Interval(period) => (DaemonSave::Interval, Some(period.as_millis() as u64)),
        };
        call(Control::Configure {
            graph_idle_ms: None,
            idle_exit_ms: None,
            save: Some(save),
            save_interval_ms,
        })
        .await?;
    }
    let addr = match call(Control::Listen {
        addr: config.addr.to_string(),
        cors: config.cors_origins.clone(),
    })
    .await?
    {
        ControlReply::Listening { addr } => addr,
        other => return Err(unexpected(&other)),
    };
    let cleanup = |revoke: bool| {
        let socket = socket.clone();
        let addr = addr.clone();
        async move {
            let _ = admin::call(&socket, Control::Unlisten { addr }).await;
            if revoke {
                let _ = admin::call(&socket, Control::TokenRevoke { name: DEFAULT_TOKEN.into() }).await;
            }
        }
    };
    let (token, generated) = match &config.token {
        Some(token) => (token.clone(), false),
        None => (crate::tokens::generate(), true),
    };
    let issued = match call(default_token(&token)).await {
        // A token `default` that an earlier `serve` did not clean up.
        Err(Error::Daemon(error)) if error.kind == ErrorKind::AlreadyExists => {
            call(Control::TokenRevoke { name: DEFAULT_TOKEN.into() }).await?;
            call(default_token(&token)).await
        },
        other => other,
    };
    if let Err(err) = issued {
        cleanup(false).await;
        return Err(err);
    }
    for graph in &config.preload {
        if let Err(err) = call(Control::Load { graph: graph.clone() }).await {
            cleanup(true).await;
            return Err(err);
        }
    }
    announce(&format!("http://{addr}"), status.daemon.pid, generated.then_some(token.as_str()))?;
    tracing::info!(%addr, "listening through the running daemon");

    let log = tokio::spawn(show_log(log_path(&store)));
    let outcome = tokio::select! {
        _ = shutdown => Ok(()),
        outcome = watch(&socket, &addr) => outcome,
    };
    log.abort();
    cleanup(true).await;
    outcome
}

/// Return when the daemon stopped answering (an error) or its listener on
/// `addr` was closed by someone else.
async fn watch(
    socket: &Path,
    addr: &str,
) -> Result<(), Error> {
    let mut failures = 0;
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        match admin::call(socket, Control::Status {}).await {
            Ok(ControlReply::Status { status }) => {
                failures = 0;
                if !status.listeners.iter().any(|listener| listener.addr == addr) {
                    tracing::info!("the listener was closed");
                    return Ok(());
                }
            },
            Ok(_) => {},
            Err(error) => {
                failures += 1;
                if failures >= 3 {
                    return Err(Error::Daemon(error));
                }
            },
        }
    }
}

/// Copy what the daemon logs from now on to stderr.
async fn show_log(path: std::path::PathBuf) {
    use tokio::io::{
        AsyncReadExt,
        AsyncSeekExt,
    };
    let mut offset = tokio::fs::metadata(&path).await.map_or(0, |meta| meta.len());
    let mut stderr = tokio::io::stderr();
    loop {
        tokio::time::sleep(POLL).await;
        let Ok(mut file) = tokio::fs::File::open(&path).await else { continue };
        let Ok(len) = file.metadata().await.map(|meta| meta.len()) else { continue };
        if len < offset {
            offset = 0;
        }
        if file.seek(std::io::SeekFrom::Start(offset)).await.is_err() {
            continue;
        }
        let mut bytes = Vec::new();
        if file.read_to_end(&mut bytes).await.is_err() {
            continue;
        }
        offset += bytes.len() as u64;
        let _ = stderr.write_all(&bytes).await;
    }
}
