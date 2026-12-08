# Agents

zmux can be driven by AI agents: an agent running inside a Tab can create
command Tabs, wait for them, read their output, send them input, and clean
them up. This guide is the user-facing version of what `zmux skill show`
prints for agents; the binary is the source of truth, so this document
summarizes rather than duplicates it.

Return to the [documentation index](../README.md).

## The skill

`zmux skill setup` installs an agent skill and, where the agent supports
it, a session-start hook:

```sh
zmux skill setup [--agent NAME] [--project] [--dry-run] [--force] [--json]
zmux skill status [--agent NAME] [--project] [--json]
zmux skill remove [--agent NAME] [--project] [--dry-run]
zmux skill show   # print the agent guide from this binary
```

The skill is a stub: it tells the agent to run `zmux skill show`, so
upgrading zmux updates what the agent knows without re-running setup.
The hook runs `zmux skill context` at session start and tells the agent
which Session, Workspace, and Tab it is in.

Supported agents:

| Agent | `--agent` | Skill | Hook |
|---|---|---|---|
| Claude Code | `claude` | `~/.claude/skills/zmux` | `~/.claude/settings.json` |
| Codex | `codex` | `~/.agents/skills/zmux` | `~/.codex/hooks.json` |
| OpenCode | `opencode` | `~/.agents/skills/zmux` | Not supported |
| Pi | `pi` | `~/.agents/skills/zmux` | Not supported |

`CLAUDE_CONFIG_DIR` and `CODEX_HOME` move Claude Code's and Codex's
configuration directories. `--project` installs into the current
repository (`.claude/skills/zmux` or `.agents/skills/zmux`) instead of
the account; hooks are not installed in project mode. `--agent` names
agents explicitly, whether or not zmux found them. `--force` replaces a
foreign skill named `zmux` that zmux did not install.

### Approving the hook

Some agents block new hooks until the user approves them: Codex asks via
`/hooks`, and Claude Code runs no hooks until the folder is trusted.
Until then the agent starts without being told it is in zmux — but the
fallback still works: every Tab's PTY environment carries `ZMUX_TAB`,
`ZMUX_WORKSPACE`, and `ZMUX_SESSION`, so the agent can discover its
context and run `zmux skill show` itself, at the cost of some tokens.
Start a new agent session inside zmux after setup so the hook runs.

`zmux skill status` reports each item as `current`, `outdated`,
`missing`, `foreign`, `unreadable`, or `unsupported`. Only what zmux
installed is removed by `zmux skill remove`.

## Driving Tabs

Every Tab is one PTY and there are no splits: new Tabs are how an agent
parallelizes. Tabs are identified by stable numeric ids (decimal
strings); list them with `zmux tab list WORKSPACE [--json]`.

```sh
TAB=$(zmux tab create WORKSPACE --name tests --json -- sh -c 'make test' | jq -r .id)
zmux tab wait --for 10m "$TAB"          # exits with the command's status
zmux tab capture "$TAB" --trim | grep -- '--- FAIL'
zmux tab send "$TAB" 'fix it' --submit # or: tab send-key "$TAB" enter
zmux tab remove "$TAB"
```

Key semantics:

- `tab create WORKSPACE [-- NAME...]` runs the command directly (no
  shell parsing; pass `sh -c '...'` for pipes). Without a command it
  opens a shell. Command Tabs are **retained after exit** so their
  output and exit code can be inspected, up to 10 exited Tabs per
  Workspace in FIFO order (the oldest is evicted first). Shell Tabs
  still close immediately when the shell exits. Running Tabs are never
  evicted.
- `tab wait TAB [--for DURATION]` blocks until the process exits and
  exits with the process's status. Durations accept `500ms`, `30s`,
  `10m`, `2h`, or bare seconds. A timeout exits nonzero (1) through
  the normal error path.
- `tab capture TAB [--trim] [--unwrap] [--json]` returns the Tab's
  screen and scrollback as plain text (about 10,000 lines of
  scrollback). Full-screen programs show only their current screen.
- `tab send TAB TEXT [--submit]` types text; `--submit` pastes and
  presses Enter as one queued unit. `tab send-key TAB KEY...` presses
  named keys (`enter`, `ctrl+c`, `shift+left`). Printable keys use a
  US layout; use `send` when exact text matters.
- `tab list` shows the foreground process and exit code (`-` while
  running), plus program status in `--json` output.

The headless Lua verbs mirror the CLI (`cmd.tab.create` with
`command = {...}`, `cmd.tab.wait`, `cmd.tab.capture`, `cmd.tab.send`,
`cmd.tab.send_key`); see [headless scripting](headless-scripting.md).

## Program status

Programs can report what they are doing with OSC 7501 (Program Status):

```
ESC ] 7501 ; state=blocked:kind=question:app=mytool:msg=<base64> ESC \
```

zmux parses root-record reports with states `idle`, `working`, `done`,
`blocked`, and `error` (plus `clear`), answers `OSC 7501 ; ?`
feature-detection queries, and exposes the result as `program_status`
(`{state, app, kind, message}`) in Tab listings, the `g.tabs`
snapshot, and the `TabProgramStatusChanged` event. Named (`id`) records
are ignored. This is what lets dashboards and attention queues know
which Tab needs you without parsing screens.

## Scope and non-goals

The agent surface is built on zmux's Session/Workspace/Tab model and its
synchronous headless Lua API. Its deliberate boundaries:

- **No splits.** There is one PTY per Tab by design; agent parallelism
  is new Tabs, never split panes.
- **No multi-host.** zmux is local-only: one Server per socket
  instance, no targeting of remote hosts, port forwards, or remote file
  copy. Multi-host support is a future feature; see
  [remote access](../explanation/remote-access.md).
- **No program resume.** Programs are not restarted after a Server
  restart. zmux sessions are ephemeral by design and this is not a
  planned feature.
- **Capture is plain text only** (no HTML/VT formats).
- **Wait is client-side polling** at the Server's 100 ms poll cadence,
  not a server-push subscription. Server-side event streaming is a
  possible future addition; the Lua `cmd.tab.wait` signature would not
  need to change.

## Security note

Everything here runs as your account on your machine, over the local
socket. A skill can do anything you can; the tab-retention and hook
mechanisms are visibility and safety aids, not a sandbox.
