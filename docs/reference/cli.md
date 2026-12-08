# CLI reference

`zmux` requires a subcommand. Run `zmux --help` for the built-in summary.

```text
zmux new [SESSION] [--strict] [--path PATH] [--socket NAME]
zmux attach SESSION [--socket NAME]
zmux list [--attach [QUERY] | -a [QUERY]] [--json] [--socket NAME]
zmux workspace list SESSION [--socket NAME]
zmux workspace last SESSION [--socket NAME]
zmux tab list WORKSPACE [--json] [--socket NAME]
zmux tab create WORKSPACE [--name NAME] [-- COMMAND...] [--json] [--socket NAME]
zmux tab capture TAB [--trim] [--unwrap] [--json] [--socket NAME]
zmux tab send TAB TEXT [--submit] [--socket NAME]
zmux tab send-key TAB KEY... [--socket NAME]
zmux tab wait TAB [--for DURATION] [--socket NAME]
zmux tab remove TAB [--socket NAME]
zmux tab last WORKSPACE [--socket NAME]
zmux skill setup|status|remove|show [--agent NAME] [--project] [--dry-run] [--force] [--json]
zmux kill SESSION [--socket NAME]
zmux server stop [--socket NAME]
zmux server status [--socket NAME]
zmux keybinds [--json]
zmux config init [--replace]
zmux config check
zmux run [--socket NAME] [--path DIRECTORY] [SCRIPT.lua | --string SOURCE] [SCRIPT_ARGS...]
```

## Sessions

`new` attaches to `SESSION` if it exists, or creates it if missing. `--strict` fails when `SESSION` already exists. Without `SESSION`, zmux creates a Session named after the launch directory, with a numeric suffix when that name is already in use. `--path PATH` sets the initial Workspace directory.

`attach SESSION` requires an existing Session. `list` prints Sessions with their Client, Workspace, and Tab counts. `list --attach [QUERY]` (or `-a [QUERY]`) starts a Client without creating a Session and prefills the Session picker with `QUERY`; a `PreAttach` hook can also choose one. Use `--attach=QUERY` or `-a=QUERY` when `QUERY` starts with `-`. Repeated flags use the last value. `kill SESSION` ends one Session and moves its Clients to another Session, or closes them if none remain.

`server status` prints whether the named Server is running and its Session count. `server stop` stops the Server and destroys all Sessions. `--socket NAME` selects an independent Server instance; unnamed instances use `default`.

`list --json` prints Sessions as JSON instead of the table.

## Workspaces and Tabs

`workspace list SESSION` prints the Workspaces in a Session, including the active Workspace and working directory. `workspace last SESSION` focuses the previously active Workspace. `tab last WORKSPACE` focuses the previously active Tab; `WORKSPACE` is a Workspace id.

### Driving Tabs (agents)

`tab list WORKSPACE [--json]` prints Tabs with their foreground process and exit code (`-` while running). `tab create WORKSPACE [--name NAME] [-- COMMAND...] [--json]` creates a Tab; with `-- COMMAND` it runs the command directly (no shell parsing) instead of a shell, and prints the new Tab id (`--json` prints `{"id": ...}`). Command Tabs are retained after exit — up to 10 exited Tabs per Workspace, FIFO by creation — so their output can be inspected; shell Tabs close when the shell exits.

`tab wait TAB [--for DURATION]` blocks until the process exits and exits with the process's status (durations: `500ms`, `30s`, `10m`, `2h`, or bare seconds). `tab capture TAB [--trim] [--unwrap] [--json]` prints the Tab's screen and scrollback as text. `tab send TAB TEXT [--submit]` types text (`--submit` pastes and presses Enter as one unit); `tab send-key TAB KEY...` presses named keys (`enter`, `ctrl+c`, `shift+left`). `tab remove TAB` closes a Tab. All `tab` subcommands except `tab last` start the Server if needed. See [Agents](../guides/agents.md) for the full agent loop.

## Scripting, keys, and config

`run` is described in the [headless scripting guide](../guides/headless-scripting.md). `keybinds` lists global bindings from the loaded configuration; `--json` emits pretty JSON on stdout. It does not connect to or start the Server, and it omits focus-scoped UI Element bindings.

`config init` installs LuaLS definitions and libraries in the data directory, plus editor config. If no `zmux.lua` exists in the config directory yet, it also scaffolds an example config (`zmux.lua`, `opts.lua`, `keybinds.lua`, and `ui/bars/`); an existing `zmux.lua` is always preserved. `--replace` overwrites managed files. `config check` validates the effective Lua config without starting the Server. See the [configuration guide](../guides/configuration.md).

## Skills

`skill setup` installs the agent skill (and session-start hook where supported) for the agents it finds; `skill status` reports install state without changing anything; `skill remove` removes what zmux installed; `skill show` prints the agent guide from this binary. `--agent NAME` (repeatable) targets specific agents (`claude`, `codex`, `opencode`, `pi`); `--project` installs into the current repository; `--dry-run` reports without changing files; `--force` replaces a foreign skill; `--json` prints machine-readable results. See [Agents](../guides/agents.md).

## Output channels

Warnings report a request that succeeded without changing state. Headless and CLI warnings go to stdout and exit zero. Errors report failed requests; they go to stderr and produce a nonzero exit status. In the TUI, both are shown as notifications and errors are also stored in `g.last_error`. See [terminology](terminology.md#output-channels).
