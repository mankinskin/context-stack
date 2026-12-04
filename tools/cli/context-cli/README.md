# context-cli

Command-line tool for context-engine graphs on the positioned stack. Every
command builds a `context_api::Request` and runs it on the backend that
`context_api::connect` returns: in process, on the store's daemon, or on a
server (`--server`), see [Where commands run](#where-commands-run);
`--format json` prints the `Response` envelope unchanged, so scripts see the
same JSON as the server and MCP transports.

The same binary runs the server (`serve`), the store daemon (`daemon`), an
interactive shell (`shell`) and the MCP server (`mcp`).

Plans: `context-api/agents/plans/20261126_PLAN_CONTEXT_TOOLS/02_CLI.md`,
`04_CLIENT_SHELL.md`.

## Usage

```text
context-cli [GLOBAL] <COMMAND>

GLOBAL
  --store <DIR>          graph store (default ./.context-engine, env CONTEXT_STORE)
  --daemon <MODE>        off | auto (default) | connect | start, env CONTEXT_DAEMON
  --server <URL>         run on a server (client mode), env CONTEXT_SERVER
  --token <TOKEN>        bearer token of the server, env CONTEXT_TOKEN
  --wait <DURATION>      wait up to DURATION for a busy graph instead of failing
  --daemon-timeout <DURATION>  wait for the daemon to start or answer (10s),
                         env CONTEXT_DAEMON_TIMEOUT
  --format <text|json>   output format (also accepted after the command)
  -q, --quiet            no progress on stderr

GRAPH COMMANDS                                    <GRAPH> = name or path/to/file.ctx
  new     <GRAPH> [--force]                       create an empty graph
  create  <GRAPH> [INPUT...] [--force]            new + read + save
  read    <GRAPH> [INPUT...] [--create] [--steps]
  search  <GRAPH> <QUERY> [--view summary|path|parents]
                  [--limit N] [--label-width N|full] [--fail-if-missing]
  show    <GRAPH> [--root <VERTEX>] [--depth N] [--format ascii|ascii-dag|dot|mermaid|json]
                  [--label-width N|full] [--max-vertices N] [--force] [-o FILE]
  vertex  <GRAPH> <VERTEX> [--limit N] [--label-width N|full] [--span A..B]
                                                  VERTEX = #index or text
  inputs  <GRAPH> [--limit N] [--label-width N|full]
  info    <GRAPH>        validate <GRAPH>
  export  <GRAPH> --format v3|native [-o FILE] [--force]
  import  <GRAPH> <FILE> [--force]
  list                   delete <GRAPH>

MODES
  shell   [GRAPH] [--graph-idle DURATION]         interactive shell (see below)
  serve   [GRAPH...] [--http ADDR] [--save on-read|interval=30s|manual]
          [--token T] [--max-body SIZE] [--render-cap N] [--max-tenants-per-token N]
          [--cors-origin O] [--static DIR]        HTTP/WebSocket server (feature `server`)
  daemon  start [--lease-idle D] [--exclusive-idle D] [--graph-idle D] [--idle-exit D]
          [--save P] [--max-queued N] [--max-tenants-per-token N]  start the store's daemon unless it runs
          stop [--force] | status                 (through its socket; `status` never starts one)
          run [--foreground] [FLAGS…]             the daemon in this process
          listen ADDR [--cors O,…] | unlisten ADDR
          token issue NAME [--permissions query,write,delete] [--value V]
          token revoke NAME | token list          per-client tokens (names and permissions only)
  lease   <GRAPH> [--exclusive] [--ttl D]         a lease in the daemon (loads the graph)
  release <GRAPH>                                 give up this client's lease
  close   <GRAPH> [--no-save] [--force]           save and unload a graph in the daemon
  mcp     [--allow-fs DIR] [--max-output SIZE] [--allow-delete] [--render-cap N]
                                                  MCP server on stdio (feature `mcp`)

INPUT (repeatable, kept in order, each becomes one reader input unless split)
  TEXT                   positional text argument
  -t, --text <TEXT>      explicit text (for text starting with '-')
  -f, --file <PATH>      a file; a directory with --recursive [--glob '*.md']
  -                      stdin (also implied when no INPUT is given and stdin is not a TTY)
  --split none|lines|paragraphs   split every source into several inputs
```

Files are read by the CLI (UTF-8 required) and sent as text labelled with
their path; stdin is labelled `<stdin>`. Directories are walked in sorted
order. A `read` or `create` whose inputs are together at least 1 kB
(1 000 bytes) shows a progress line, see [Progress](#progress).

`show -o FILE` writes atomically and infers the format from the extension
when `--format` is not given: `.dot`, `.mmd`, `.md` (mermaid in a fenced
block), `.json`. Graphs larger than the render gate (64 vertices / 4 096
label chars) are refused; render a subgraph with `--root` or pass `--force`.

`export --format native` writes the `.ctx` bytes to `-o FILE` (to stdout
only as the base64 envelope with `--format json` before the command).
`import` detects native files by their `CTXG` magic, anything else is read
as a v3 interchange JSON document.

stdout carries only the result; errors (`error: …`), hints (`hint: …`),
notes (`note: …`), progress and wait lines go to stderr.

### Vertices and labels

`VERTEX` is `#index` or the exact text of a vertex. In bash, `#` starts a
comment after a space, so quote indices: `vertex notes '#36'`. When bash
dropped the index, the usage error ends with
`hint: in bash, quote vertex references: '#36'`.

Labels are cut at 80 chars (`…`). `--label-width N|full` sets the width
on `vertex`, `search`, `show` and `inputs` (`inputs` prints each input's
text only with this option). `vertex --span A..B` prints chars `A..B` of
the vertex (end exclusive) to read a long text in pieces; a span beyond
the vertex width fails and names the width.

`vertex` prints a composition header: `composition: N children (disjoint
cover)` when the children follow each other, `(overlapping cover)` when
they overlap (the reader keeps every overlapping decomposition). Parents
are all listed unless `--limit N` is given: `parents (3 of 133):`.
`search --view parents` lists at most 50 parents by default
(`2 parents (of 133)` when cut).

Removed options (`search --view contexts|occurrences`, `--width`,
`--max-depth`, `stats`, `read --dry-run`) are usage errors (exit 2).

### Progress

A `read` or `create` whose text inputs are together at least 1 kB (1 000
bytes, all inputs summed) draws one line on **stderr**, redrawn in place
every 200 ms, when stderr is a terminal; `-q` suppresses it, and piped or
redirected stderr never receives it (no `\r` or escape codes). The line is
cleared before the result is printed. It shows the input being read
(`N/M` in front when there are several items after `--split`), a bar and
percentage of all characters of the command, characters read, elapsed time
and an estimate of the remaining time:

```text
⠹ notes.txt  [##########----------]  52%  260 000/500 000 chars  2m 10s  ETA ~2m 05s
⠋ notes.txt  [--------------------]   0%  0/500 000 chars  0m 12s  ETA estimating…
⠸ 2/5 chapter-02.txt  [######--------------]  30%  121 000/400 000 chars  1m 40s  ETA ~4m
⠼ 3/5 chapter-03.txt  [##########----------]  49%  196 400/400 000 chars  3m 02s  ETA ?
⠴ saving graph…  400 000 chars  6m 18s
⠦ finishing…  400 000 chars  6m 18s
```

`ETA estimating…` is shown during the first 2 s and until there is progress,
`ETA ?` after 10 s without progress (one long step). The estimate comes
from the rate of the last 10 s; it is rounded to 5 s below an hour, written
without seconds when they round to 0 (`~4m`) and in hours and minutes above
an hour (`~1h 05m`). `saving graph…` is shown while the graph is saved,
`finishing…` when all characters are read and no save follows (manual
save). The width comes from `COLUMNS` (default 80): on narrow
terminals the bar shrinks and is dropped first, then the label is
shortened in the middle (`ch…02.txt`), then counts and elapsed time go.

Remote reads show the same line from the server's `read_progress` events
of this command only (each request, and each streamed group of a large
`read`, runs under its own request id). If the event subscription fails,
the command still runs and stderr shows `warning: no read progress:
<message>` (not with `-q`).

| Exit code | Meaning |
|---|---|
| 0 | success (a search without match too, unless `--fail-if-missing`) |
| 1 | command error: not found, already exists, locked, gate refused, invalid input, unsupported; `validate` found errors; `--fail-if-missing` and the query is not (fully) found |
| 2 | usage error |
| 3 | I/O error, invalid UTF-8 input, corrupt graph file |

## Examples

Index a folder of notes and explore it:

```bash
# one input per file, in directory order
context-cli create notes -f ~/notes --recursive --glob '*.md'
context-cli info notes

# is a phrase in the graph, and in which larger vertices?
context-cli search notes "context engine"                  # found: vertex #… or inside a host
context-cli search notes "context engine" --view parents --limit 10

# add today's note later; saved atomically, nothing written on error
context-cli read notes -f ~/notes/2026-11-26.md

# script use: exit 1 if missing
context-cli search notes "TODO(linus)" --fail-if-missing -q && echo "open todos"
```

Explore vertices (on the graph of `create demo "abcabca" "bcab"`):

```text
$ context-cli vertex demo '#3'                         # by index; quote '#' in bash
#3 "abcabca"  width 7
composition: 3 children (overlapping cover)
  @0     #4 "abca"
  @1     #7 "bcab"
  @3     #4 "abca"
parents: none
input: [0]
$ context-cli vertex demo bca --limit 1                 # by text
#6 "bca"  width 3
composition: 3 children (disjoint cover)
  @0     #1 "b"
  @1     #2 "c"
  @2     #0 "a"
parents (1 of 2):
  #4 "abca"  width 4  @1
$ context-cli vertex demo '#3' --span 2..6 | head -1
#3 chars 2..6 "cabc"  width 7
$ context-cli vertex demo '#3' --span 0..9
error: invalid input: span 0..9 is outside vertex #3 of width 7
$ context-cli inputs demo --label-width full
2 inputs
  [0] <text>  7 chars → #3  2026-12-02T17:48:19.290Z
      "abcabca"
  [1] <text>  4 chars → #7  2026-12-02T17:48:19.290Z
      "bcab"
$ context-cli show demo --root '#3' --depth 1
Grammar layout (aligned)
Leaves (not expanded): abca, bcab

(abcabca) -> [abca@0, bcab@1, abca@3]
```

Read a long input back in full: `context-cli vertex notes '#36'
--label-width full`.

Small graphs: draw and export:

```bash
context-cli create demo "abcabca" "bcab"
context-cli show demo                                   # ASCII layers
context-cli show demo --format mermaid -o demo.md       # fenced mermaid block for docs
context-cli show demo --format dot | dot -Tsvg > demo.svg
context-cli show notes --root "context engine" --depth 2 --format dot -o ce.dot  # subgraph of a big graph
context-cli export demo --format v3 -o demo.v3.json     # oracle interchange format
context-cli import demo2 demo.v3.json
```

Pipelines and stdin:

```bash
git log --format=%s | context-cli create commits --split lines
journalctl -u myservice --since today -o cat | context-cli read logs --create --split lines
context-cli search commits "fix(" --view parents --format json \
  | jq -r '.ok.search.parents[].parent.label'
```

## Server and client mode

`context-cli serve` keeps graphs in memory (the `context-http` server; flags
as `context-http`, see `tools/http/context-http/README.md`). It is the
store's daemon in the foreground with a public listener and never exits when
idle; if a daemon already runs on the store, `serve` attaches to it and starts
no second process. It prints one line
`{"listening":"http://127.0.0.1:7878","pid":1234}` on stdout (port 0 binds an
ephemeral port; with a generated token, also `"token"`) and saves dirty
graphs on Ctrl-C / SIGTERM. Every request of the listener needs a token:
`--token T` becomes the token `default`, else one is generated and printed.
`context-cli daemon token issue NAME [--permissions query,write,delete]` creates a
per-client token through the store's socket. Its value is printed once; the
daemon keeps only its hash, in memory, so a restart forgets all tokens. The
permissions are independent: `query` (queries, `status` and leases), `write`
(`read`, `create`, `import`, `save`, `close`) and `delete` (`delete`, and
overwriting with `new`, `create` or `import`). `token revoke NAME` ends the
token's tenants and refuses the value from then on; `token list` shows names
and permissions only. Public listeners take the token in `Authorization` (or, for a browser's
WebSocket, `Sec-WebSocket-Protocol`; see the
[context-http README](../../http/context-http/README.md#scopes-and-tokens)).

### Where commands run

Every command obtains its backend from `context_api::connect`; the result
depends only on the flags and on whether the store's daemon runs (it runs
while its lock is held: `<store>/.daemon.lock`, or the lock in the private
directory outside the store when others can write to the store):

| `--daemon` | daemon running | no daemon |
|---|---|---|
| `off` | in process; a graph the daemon holds is `locked`, with hints | in process |
| `auto` (default) | the daemon; its errors are errors, never a run in process | in process, nothing is started |
| `connect` | the daemon | error `daemon unavailable` with hints |
| `start` | the daemon | starts it, then uses it |

- `--server URL` or `CONTEXT_SERVER` → that server (`--token` /
  `CONTEXT_TOKEN`: a token of the server). `--daemon` on the command line
  wins over `CONTEXT_SERVER`; `--server` and `--daemon` on one command line
  are a usage error.
- The daemon is reached through its socket (`<store>/.daemon.sock`; under
  `$XDG_RUNTIME_DIR` for long store paths; in `/tmp/context-engine-<uid>/`
  for a store that others can write to, which also keeps the lock and the
  log there); the client refuses a socket owned
  by another user or served by a process of another user before sending
  anything.
- Hosts: a daemon runs in a binary with `daemon run`: `context-cli` (built
  with the `server` feature, the default) or `context-http`. The host is the
  calling binary if it has `daemon run`, else `context-http` next to it, else
  `context-http` on `PATH`. `context-mcp` hosts none. Without a host,
  `--daemon start` fails with `daemon unavailable` and the install hint.
- `--daemon start` (and `daemon start`) spawns `daemon run` of the host in its own session, with
  stdin/stdout on `/dev/null`, stderr in the daemon log (`<store>/.daemon.log`), the store as
  working directory and only `PATH`, `HOME`, `XDG_RUNTIME_DIR` and `RUST_LOG`
  in its environment. Clients starting at once start one daemon. The daemon
  exits when idle (`--idle-exit`, 15 min).
- Failures are errors, never a fallback. `daemon unavailable` (no daemon in
  `connect`; a daemon that does not start or answer in any mode that uses
  one), `daemon incompatible` and `locked` (in process, while the daemon holds
  the graph) print hints. `auto` does not load the graph in process when a
  running daemon fails.
- A daemon of another protocol is replaced by `--daemon start` when it is
  idle, and is an error `daemon incompatible` with hints otherwise. Another
  version or build of the same protocol gives one `note:` on stderr.
- In process, one-shot commands lock their graphs for the command; the shell
  keeps graphs in memory without holding their file locks (lease mode), and
  `shell --graph-idle D` unloads graphs unused for `D`. `--wait D` waits for
  a file lock held by another process (`waiting for g: file lock held by
  pid N`).
- An in-process load that takes longer than a second prints `hint: graph g
  loaded in 2.2 s; `--daemon start` keeps it loaded` once.
- A request queued in the daemon shows `waiting for g: write by mcp:chat-2
  (~1m 10s left), 1 ahead` (without the time while no estimate exists), on
  a terminal in place, otherwise as lines.

`lease`, `release`, `close` and `daemon …` always talk to the daemon (mode
`connect`; `daemon start`: `start`; `daemon status` reports `running: false`
without starting one). Leases belong to the client that took them: a lease
of a one-shot `lease` command ends after the daemon's `--lease-idle`, since
the command keeps no event channel open; the shell's `:lease` lasts while
the shell runs.

Servers are never discovered: the store daemon's socket, derived from
`--store`, takes the place of discovery (see the daemon plan
`context-api/agents/plans/20261201_PLAN_CONTEXT_DAEMON.md`). Outputs are
identical in all modes. Files and stdin are always read by the CLI and sent as text (the
server needs no `--allow-fs`); a `read` input larger than 1 MiB is sent
through the streamed `POST /v1/graphs/{g}/read` route, one input per request
in order, and the reports are merged into one. Progress of remote reads
(also of streamed ones) comes from the server's WebSocket events, see
[Progress](#progress).

```bash
# the store's daemon with a public listener; the CLI on this machine reaches it through the socket
context-cli serve wiki &                              # prints {"listening":"http://127.0.0.1:7878","pid":…}
context-cli search wiki "black hole" --view parents   # no token needed on the socket
context-cli read wiki -f new_article.txt              # no reload, no lock conflict

# a remote client: the URL and a token of that listener
export CONTEXT_SERVER=http://indexhost:7878 CONTEXT_TOKEN=...
context-cli search docs "deploy key"

# shared team index on a host
context-cli serve docs --http 0.0.0.0:7878 --token "$CONTEXT_TOKEN" --save interval=60s
```

An unreachable server is an I/O error (exit 3) naming the URL; a missing or
wrong token is refused (exit 1) with a hint. Only `http://` URLs are
supported by the client.

## Shell

```text
$ context-cli shell corpus            # in process, on the daemon, or remote with --server
corpus> search "brown fox" --view parents
corpus> vertex #36 --label-width full
corpus> read -f notes/today.md
corpus> use other                     # switch the default graph
other> show --root "abc" --format mermaid
other> :format json                   # shell settings start with ':'
other> :server http://10.0.0.5:7878   # run on a server from now on
other> :events on                     # print graph_changed / saved events of other clients
other> exit
```

(The `# …` notes above explain the lines; they are not shell input.)

- A line is a graph command without the program name, parsed by the same
  clap definitions as the CLI (`help`, `help search`). Quoting follows
  POSIX (single and double quotes, backslash escapes), but `#` starts a
  comment only at the start of a line: `vertex #36` works unquoted, and
  `vertex #36 # note` passes `#` and `note` as arguments.
- Default graph: `shell GRAPH` or `use GRAPH`. A command that misses a
  required argument is retried with the default graph inserted as its first
  argument: `search bca` = `search GRAPH bca`, `info` = `info GRAPH`. A
  command with all its positionals still names its own graph
  (`search other bca`). Give `read`/`create` texts with `-t` (`read -t xyz`),
  since a lone positional is taken as the graph; stdin is never read as
  input in the shell.
- Settings: `:format text|json`, `:server URL`, `:daemon off|auto|connect|start`,
  `:local` (= `:daemon off`), `:events on|off`, `:status`, `:lease GRAPH
  [shared|exclusive]`, `:release GRAPH`, `:close GRAPH`, `:help`, `:quit`
  (also `exit`, `quit`, Ctrl-D).
- In process: one session keeps the graphs in memory without holding their
  file locks between commands (lease mode); every read saves.
- On the daemon: the shell registers as a tenant of kind `shell` and keeps
  its event channel open (so its `:lease` lasts while it runs); `:status`
  also prints the daemon's status.
- On a server or the daemon: with `:events on`, `graph_changed` and `saved`
  events of other clients (e.g. an agent) are printed above the prompt.
- On a terminal: line editing, completion of commands, settings and
  `--flags`, history in `$XDG_STATE_HOME/context-cli/history`
  (`~/.local/state/context-cli/history`).
- When stdin is not a terminal, commands are read line by line without
  prompt or history (empty lines and lines starting with `#` are skipped); the exit code
  is that of the last failed command (0 if all succeeded):

```bash
printf 'search bca\nread -t xyzxyz\ninfo\n' | context-cli shell demo
```

## MCP

## MCP

`context-cli mcp` serves the `context-mcp` tools on stdio, with the same tools
and policies as `context-mcp` (`tools/mcp/context-mcp/README.md`). Without
`--daemon` it is a client of the store's daemon (`--daemon start`: the daemon
is started if none runs), so its graphs are shared with the shell and other
agents. `--daemon off` keeps graphs in this process. `--server URL` makes it a
proxy: every tool call goes to the running server, with `--token` or
`CONTEXT_TOKEN`. In every mode `files` are read by this process under its
`--allow-fs`, and `--max-output`, `--allow-delete` and `--render-cap` apply.

```bash
context-cli mcp --store .context-engine --allow-fs .                 # on the store's daemon
context-cli mcp --daemon off --store .context-engine --allow-fs .    # in process
context-cli mcp --server http://127.0.0.1:7878 --token "$CONTEXT_TOKEN"   # proxy
context-cli shell research     # then `:events on` shows the agent's reads as graph_changed events
```

```json
{
  "servers": {
    "context": {
      "command": "context-cli",
      "args": ["mcp", "--store", "${workspaceFolder}/.context-engine", "--allow-fs", "${workspaceFolder}"]
    }
  }
}
```

The `.mcp.json` of the repository uses `context-mcp` instead; see
[context-mcp](../../mcp/context-mcp/README.md#client-configuration).

## Features

| Feature | Default | Adds |
|---|---|---|
| `server` | yes | `serve` and `daemon run` (context-http, tokio); without it the CLI is not a daemon host |
| `mcp` | yes | `mcp` (context-mcp, tokio) |

Client mode and the shell are always built (blocking `ureq` / `tungstenite`,
no async runtime): `cargo build -p context-cli --no-default-features`.

## Tests

```bash
cargo test -p context-cli
```

Integration tests (`tests/`) run the binary against a temporary store with
`assert_cmd`; `tests/client.rs` (client equivalence, `--server` only, shell,
events, tokens) and `tests/mcp_proxy.rs` start `context-cli serve` child
processes on ephemeral ports. `tests/daemon.rs` covers the `--daemon` modes,
starting the daemon, the daemon host lookup, version and protocol checks,
the socket owner check, the spawned daemon's environment, wait lines and the
load-time hint; `tests/guard.rs` fails if a front end under `tools/*/src`
constructs a `Session`, a `RemoteBackend` or a socket client instead of
calling `context_api::connect`.
