# Stage 4 — Client mode and interactive shell

Part of [20261126_PLAN_CONTEXT_TOOLS](README.md). Depends on
[stage 2](02_CLI.md) and [stage 3](03_SERVER.md).

> **Update 2026-12-02:** the `occurrences` view used in the examples was
> removed by [20261202_PLAN_TRANSPORT_SCOPE](../20261202_PLAN_TRANSPORT_SCOPE.md); the shell no longer uses `shell_words::split`: `#` starts
> a comment only at the start of a line (`vertex #36` works unquoted).
>
> **Update 2026-12-03:** the connection (§4.3) and the shell settings (§4.4)
> are those of the store daemon ([20261201_PLAN_CONTEXT_DAEMON](../20261201_PLAN_CONTEXT_DAEMON.md)).
> The text below describes the current state.

## 4.1 Purpose

- Run every CLI command against a running server (`--server URL`) or the
  store's daemon, so a background process serves a large graph and each
  command costs one request instead of a full load.
- An interactive shell (`context-cli shell`) that works in process, on the
  daemon or remotely, with history, completion and live read progress.
- The same `RemoteBackend` is the client side for the proxy mode of
  `context-cli mcp --server`, and the protocol reference for the viewer frontend.

The connection is made by `context_api::connect` (feature `client`), used by
the CLI, the shell and `context-mcp`.

## 4.2 `Backend`

`Backend` (`context-api/src/session/backend.rs`) is the trait the front ends call:
`execute`, and `execute_observed` for a request whose read progress and waits
go to a sink. Its implementations are `Session` (in process) and
`RemoteBackend` (`client` feature), which talks HTTP over TCP or over the
daemon's Unix socket. Requests use blocking `ureq` 3; a tenant's event stream
uses `tungstenite`. `context_api::connect` returns the backend of the chosen
route; `Connection::backend()` gives it as `Arc<dyn Backend>`.

## 4.3 Selecting the backend

Order of precedence:

1. `--server URL` or `CONTEXT_SERVER` → that server (`--token` /
   `CONTEXT_TOKEN`). `--server` and `--daemon` on one command line are a usage error.
2. Otherwise `--daemon off|auto|connect|start` (env `CONTEXT_DAEMON`). The
   CLI defaults to `auto`; `context-mcp` and `context-cli mcp` default to
   `start`. "Running" means a held `<store>/.daemon.lock`; the daemon's socket
   is derived from `--store`. The table of the
   [context-cli README](../../../../tools/cli/context-cli/README.md#where-commands-run)
   lists what each mode does.

Servers are never discovered: `<graph>.ctx.server.json` is not written or read.

Input files and stdin are read client-side and sent as text (stage 2
§2.4); large inputs (> 1 MiB) use the streamed `POST .../read` route.

## 4.4 Shell

```text
$ context-cli shell corpus            # in process, on the store's daemon, or remote with --server
corpus> search "brown fox" --view parents
corpus> read -f notes/today.md
corpus> use other                     # switch the default graph
other> show --root "abc" --format mermaid
other> :format json                   # shell settings start with ':'
other> :daemon connect                # the store's daemon, which must run
other> :server http://10.0.0.5:7878   # run on a server from now on
other> :events on                     # print graph_changed events from other clients
other> exit
```

- Line grammar = the CLI grammar without the program name and with an
  optional default graph (`use`), parsed by the same clap definitions
  (`try_parse_from(shell_words::split(line))`), so the shell and the CLI
  cannot diverge.
- Shell-only commands start with `:`: `:format`, `:server`, `:daemon`,
  `:local` (= `:daemon off`), `:events`, `:status`, `:lease`, `:release`,
  `:close`, `:help`, `:quit`.
- In process the shell keeps graphs loaded without file locks between
  commands, and every write saves (there is no save setting).
- On the daemon or a server the shell's WebSocket is its event channel, so
  its `:lease` lasts while it runs. `:events on` prints `graph_changed` and
  `saved` events of other clients above the prompt (rustyline `ExternalPrinter`).
- Completion: command names, flags, graph names (`List`), and — for
  `search`/`vertex` — no content completion (would need a content index).
- History in `$XDG_STATE_HOME/context-cli/history` (reuse the existing
  repl setup).

## 4.5 Tests

| Test | Asserts |
|---|---|
| `client_equivalence` | the stage-2 CLI integration suite runs twice: local and with `--server` against an in-test server; outputs (text and JSON) identical |
| `tests/daemon/` | the `--daemon` modes: `auto` uses a running daemon and runs in process only without one; `connect` on a cold store fails with `daemon unavailable` and hints; a daemon that cannot start is an error, never a fallback |
| `client_files_are_local` | `read -f` with `--server` sends text; the server needs no `--allow-fs` |
| `shell_script` | `context-cli shell < script.txt` (non-TTY mode reads commands line by line) produces the expected transcript, local and remote |
| `shell_events` | two remote shells; a read in one produces a `graph_changed` line in the other |
| `token` | wrong token → clear error, exit 1 |

```bash
cargo test -p context-cli --test client --test daemon
# manual
context-cli serve corpus &                          # the store's daemon with a public listener
context-cli read corpus -f new.txt                  # through the daemon's socket
context-cli --server http://127.0.0.1:7878 --token "$CONTEXT_TOKEN" search corpus "fox"
context-cli shell corpus
```
