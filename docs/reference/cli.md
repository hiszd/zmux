# CLI reference

`zmux` requires a subcommand. Run `zmux --help` for the built-in summary.

```text
zmux new [SESSION] [--strict] [--path PATH] [--socket NAME]
zmux attach SESSION [--socket NAME]
zmux list [--attach [QUERY] | -a [QUERY]] [--socket NAME]
zmux workspace list SESSION [--socket NAME]
zmux workspace last SESSION [--socket NAME]
zmux tab last WORKSPACE [--socket NAME]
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

## Workspaces and Tabs

`workspace list SESSION` prints the Workspaces in a Session, including the active Workspace and working directory. `workspace last SESSION` focuses the previously active Workspace. `tab last WORKSPACE` focuses the previously active Tab; `WORKSPACE` is a Workspace id.

## Scripting, keys, and config

`run` is described in the [headless scripting guide](../guides/headless-scripting.md). `keybinds` lists global bindings from the loaded configuration; `--json` emits pretty JSON on stdout. It does not connect to or start the Server, and it omits focus-scoped UI Element bindings.

`config init` installs LuaLS definitions and libraries in the data directory, plus editor config. If no `zmux.lua` exists in the config directory yet, it also scaffolds an example config (`zmux.lua`, `opts.lua`, `keybinds.lua`, and `ui/bars/`); an existing `zmux.lua` is always preserved. `--replace` overwrites managed files. `config check` validates the effective Lua config without starting the Server. See the [configuration guide](../guides/configuration.md).

## Output channels

Warnings report a request that succeeded without changing state. Headless and CLI warnings go to stdout and exit zero. Errors report failed requests; they go to stderr and produce a nonzero exit status. In the TUI, both are shown as notifications and errors are also stored in `g.last_error`. See [terminology](terminology.md#output-channels).
