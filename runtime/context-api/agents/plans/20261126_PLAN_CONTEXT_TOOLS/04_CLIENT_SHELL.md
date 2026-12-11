# Stage 4 — Client mode and interactive shell

Part of [20261126_PLAN_CONTEXT_TOOLS](README.md). This is the as-built
reference; the current CLI usage and command examples are in the
[context-cli README](../../../../tools/cli/context-cli/README.md).

## 4.1 Client architecture

`context-api` is the graph-free client and protocol layer: it owns
`Request`/`Response`, `Backend`, `RemoteBackend`, `connect`, daemon paths,
`ProgressView` and shared display text. `context-daemon` owns
`TenantSession`, `LoadedGraph`, `Graphs`, `GraphAccess` and `Host`; only
`context-http` runs the daemon. The CLI and shell are pure clients and send
requests through `context_api::connect`; there is no in-process backend.
See the [crate map](../../../../README.md#repository-map).

`--daemon connect` requires the store daemon to be running. `--daemon start`
(default) connects to it or starts `context-http daemon run`; failure is
reported rather than falling back to an in-process graph. `--server URL`
uses the explicitly configured server. Daemon sockets and related files are
derived by `DaemonPaths`; their exact locations are in the
[context-api README](../../../../context-api/README.md#daemon-files).

## 4.2 One request per read

A CLI `read` sends all its inputs in one `Request`. Small bodies use
`POST /v1/execute`; larger multi-input reads use the framed
`application/x-context-inputs` body on the read route. The framed request
contains the labels, byte lengths and character lengths for each input.
Limits and framing details are in the
[context-http README](../../../../tools/http/context-http/README.md#framed-read-body).

The CLI reads files and stdin locally, then sends text; the daemon does not
read client paths. Splitting and normalization use `context_api::input`.

## 4.3 Progress and observation

The daemon sends a `progress` event with `loading`, `reading`, `running`,
`saving` or `blocked` phase; `starting` is client-side. Reading amounts are
chars and loading/saving amounts are bytes. `ProgressView` counts elapsed
and remaining time between events using the client's clock.

Clients that display progress use a per-request `ObserveToken` over a
WebSocket, not a graph-wide event topic. A token names only the request
that carries it; it does not identify a request by its wire request id.
CLI display behavior is documented in its
[Progress section](../../../../tools/cli/context-cli/README.md#progress).

## 4.4 Shell

`context-cli shell [GRAPH]` is the interactive client. It supports the CLI
commands plus shell-only `:` commands for switching servers, daemon mode,
format, event display, leases and status. Shell usage, event behavior,
completion and history are maintained in the
[context-cli README](../../../../tools/cli/context-cli/README.md).

## 4.5 Tenant lifetime and limits

A long-lived `Connection` registers a tenant and sends `Control::End` when
closed. An event channel keeps the tenant alive while open; when its last
channel closes, pinned leases are capped by the idle timeout. Each tenant
may open at most 16 event channels. Public-listener tokens have a separate,
configurable live-tenant cap (64 by default); the store socket has no such
token cap. Public listener authentication uses `Authorization: Bearer …`
or a WebSocket bearer subprotocol, never `?token=`.

Names and the tenant/end implementation are documented in the
[context-http README](../../../../tools/http/context-http/README.md#store-daemon).
Telemetry variables forwarded to a spawned daemon are documented in
[context-telemetry](../../../../context-telemetry/README.md).
