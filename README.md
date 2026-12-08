# zmux

A local terminal multiplexer with a background Server, multiple TUI Clients, PTY-backed Tabs, and a Lua-configurable interface.

Sessions survive Client detachment, and Lua owns bars, dialogs, key bindings, themes, and other UI Elements.

## Features

- Named Sessions with Workspaces, Tabs, and PTY-backed terminals.
- Multiple Clients attached to one Session with shared selection state and one shared PTY geometry.
- Automatic background Server with independent named socket instances.
- Versioned Lua configuration API, overridable Lua defaults, and typed LuaLS definitions.
- Retained, client-local UI Elements: Bars, Drawers, Modals, Popovers, Bottom Panels, Toasts, Layouts, and Text nodes.
- Headless Lua scripting against the Server without starting a TUI.
- Agent driving: command Tabs with wait/capture/send, program status (OSC 7501), and an installable agent skill (`zmux skill setup`). See [Agents](docs/guides/agents.md).

## Requirements

- Rust 1.88 or newer to build from source. LuaJIT is vendored; no system Lua installation is needed.
- A local Unix-like socket or Windows named pipe, depending on the platform.
- The built-in configuration uses `/usr/bin/fish` on Unix. Set `opt.default_shell` in your config if you use a different shell; without an explicit setting, zmux falls back to `$SHELL` on Unix (`/bin/sh` as last resort) and on Windows prefers `pwsh`, then `powershell`, then `cmd.exe`.

## Install and quick start

Build from a checkout and put `zmux` on your `PATH`:

```sh
cargo install --path .
```

Start a Session named after the current directory, or create/attach to a named Session:

```sh
zmux new
zmux new project
zmux attach project
zmux list
zmux list --attach work
zmux workspace list project
```

`new NAME` attaches to an existing Session or creates it if missing. Add `--strict` to fail when the Session already exists. `--path DIR` chooses the initial Workspace directory. `list --attach [QUERY]` opens the Session picker with `QUERY` prefilled; the last `--attach` value wins. `--socket NAME` selects an independent Server instance:

```sh
zmux new review --path /work/review
zmux new review --strict
zmux new --socket work
zmux list --socket work
zmux server status --socket work
```

Run `zmux --help` for the full command list, or see the [CLI reference](docs/reference/cli.md).

## Session model

- A **Session** is a named, Server-owned collection of Workspaces. Its active Workspace and each Workspace's active Tab are shared across attached Clients and resume after detach. Sessions are ephemeral: stopping the Server destroys them.
- A **Workspace** groups Tabs and supplies the starting directory for new Tabs. A shell's `cd` does not change the Workspace directory.
- A **Tab** is one PTY-backed terminal. It may have an optional custom name; otherwise the Bar shows the foreground process name, or only the index.

Shared PTYs use the largest usable pane dimensions among attached Clients; each Client renders the shared screen in its own viewport. There is no built-in Workspace Drawer; Workspace navigation and UI are supplied by overridable Lua defaults and configurable UI Elements.

See [terminology](docs/reference/terminology.md) for the precise vocabulary and [Sessions and Workspaces](docs/guides/sessions.md) for the lifecycle details.

## Lua configuration

The default user config is `zmux/zmux.lua` under the platform config directory: `$XDG_CONFIG_HOME` (or `~/.config`) on most Unix-like systems, `~/Library/Application Support` on macOS, or `%APPDATA%` on Windows. Set `ZMUX_CONFIG` to use an explicit file. If no file exists, zmux uses its built-in defaults.

```sh
zmux config init      # install LuaLS definitions, libraries, and an example config (if none exists)
zmux config check     # validate the effective config without starting the Server
```

A config must declare `opt.config_version = 1` as its first executable statement:

```lua
opt.config_version = 1

cmd.key.bind("tw", function()
    cmd.tab.remove()
end, { desc = "Close the focused tab" })
```

Key sequences follow the configured prefix (`<C-Space>` by default). Run `zmux keybinds` to list the bindings from your effective config, or `zmux keybinds --json` for JSON output. Live reload is opt-in with `opt.live_reload = true`; `cmd.config.reload()` requests a reload at runtime.

See the [configuration guide](docs/guides/configuration.md), [UI Elements guide](docs/guides/ui-elements.md), and [Lua API reference](docs/lua-api.md).

## Headless scripting

`zmux run` executes Lua against the Server without opening a TUI. It does not load `zmux.lua`. Options precede the script file or `--string` source; later arguments are available as `args[1]`, `args[2]`, and so on.

```sh
zmux run --socket project --path /work/project script.lua first-arg
zmux run --string 'local s = cmd.session.list(); print(#s)'
```

Headless commands take a single options table, use stable numeric string ids, and return `list` results directly:

```lua
local session_id
cmd.session.create({
    name = "project",
    workspace_name = "main",
    callback = function(id) session_id = id end,
})

local workspaces = cmd.workspace.list({ session = session_id })
print(workspaces[1].id, workspaces[1].working_directory)

cmd.server.stop()
```

Names cannot contain `:`. See the [headless scripting guide](docs/guides/headless-scripting.md) for the complete execution model.

## Logs and scope

Normal operations and errors are appended to `zmux.log` in the platform state/log directory. `ZMUX_LOG` overrides its path. Detailed timing events are opt-in with `ZMUX_TRACE=1` and go to `zmux-trace.log` beside the normal log, or to `ZMUX_TRACE_LOG`. See [configuration options](docs/reference/config-options.md) for the default paths.

Sessions are not persisted across Server restarts, and remote access is deferred; see [remote access](docs/explanation/remote-access.md).

## Documentation

Start at the [documentation index](docs/README.md). It separates user guides, reference material, architecture notes, and historical documents.

## Contributing

See the [contribution guide](docs/contributing/contribution-guide.md).
