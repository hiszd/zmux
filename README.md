# zmux

A local terminal multiplexer with a background Server, multiple TUI Clients, PTY-backed Tabs, and a Lua-configurable interface.

## Run

```sh
cargo run
```

The command is required. Create a new Session with an automatically generated numeric name, one Workspace, and one Tab. `--path` sets the initial Workspace directory; without it, zmux uses the current directory:

```sh
cargo run -- new --path /path/to/project
```

Create or attach to a named Session:

```sh
cargo run -- new project
```

`new` uses ensure semantics: it attaches to the requested Session when it exists, or creates a new Session when it does not. Add `--strict` to fail when the named Session already exists:

```sh
cargo run -- new project --strict
```

Attach to an existing Session by name with the explicit attach command:

```sh
cargo run -- attach project
```

A named socket instance runs an independent Server and Session set:

```sh
cargo run -- new --socket project
cargo run -- attach project --socket project
cargo run -- list --socket project
cargo run -- workspace list project --socket project
cargo run -- kill project --socket project
cargo run -- server status --socket project
cargo run -- server stop --socket project
```

List the Workspaces in a Session, including the active Workspace and each working directory:

```sh
cargo run -- workspace list project
```

Run Lua against the Server without opening a TUI Client. Choose either a positional file path or inline source with `--string`. Options precede the source; arguments after it are available in Lua as `args[1]`, `args[2]`, and so on. `--path` supplies the launch directory used when a script creates a Session:

```sh
cargo run -- run --socket project --path /path/to/project script.lua first-arg second-arg
cargo run -- run --socket project --path /path/to/project --string 'cmd.session.list(function(s) print(#s) end)' first-arg
```

The script runs in a clean Lua environment and does not load `zmux.lua`. Its Server-owned operations use `cmd.session`, `cmd.workspace`, `cmd.tab`, and `cmd.server`; list calls accept callbacks. Selectors use qualified IDs (`session`, `session:workspace`, `session:workspace:tab`). Names cannot contain `:`. Workspace and Tab names omitted at creation use the first unused numeric sibling name; the initial Workspace defaults to the launch directory basename. For example:

```lua
cmd.session.create("project", { workspace_name = "main" })
cmd.workspace.list("project", function(workspaces)
    print(workspaces[1].id, workspaces[1].working_directory)
end)
cmd.server.stop()
```

The Server starts automatically in the background and remains alive while Sessions exist, including when all Clients detach. Sessions are ephemeral: stopping the Server destroys them. Unix-like systems use a socket under `$XDG_RUNTIME_DIR`, falling back to a private per-user runtime directory with a warning; Windows uses a user-scoped named pipe.

## Session model

- **Session**: named collection of Workspaces. Sessions created without a name receive the first unused numeric name represented as a string. Active Workspace and Tab state is shared across attached Clients and resumes after detach or switching away.
- **Workspace**: collection of Tabs with a working directory. Its display name defaults to the directory basename, unless explicitly named. New Tabs start there; changing a shell's current directory does not change the Workspace directory.
- **Tab**: exactly one PTY-backed terminal.

A runtime config callback can create a new Session and switch the current Client to it with `cmd.session.create(name, options)`. Omit `name` to use the first available numeric name. A duplicate explicit name is an error. `options.working_directory` defaults to the active Workspace directory, and `options.workspace_name` optionally names the initial Workspace:

```lua
cmd.key.bind("sn", function()
    cmd.session.create("review", { workspace_name = "main" })
end, { desc = "Create a review session" })
```

There is no built-in Workspace Drawer. Workspace selection remains available through Lua-bound commands such as `cmd.workspace.next()` and `cmd.workspace.previous()`; custom navigation UI can be built with the configurable UI Elements. Shared PTYs use the largest attached Client pane dimensions; each Client renders the shared screen in its own viewport.

Workspace and Session dialogs are overridable Lua defaults under `cmd.workspace.ui.*`, `cmd.session.ui.*`, and `cmd.tab.ui.*`. The full command contract, result shapes, and execution-context matrix live in [`docs/lua-api.md`](docs/lua-api.md).

## Lua configuration

The default user configuration is `zmux/zmux.lua` under the platform's standard config directory: `$XDG_CONFIG_HOME` (or `~/.config`) on Linux and other Unix-like systems, `~/Library/Application Support` on macOS, or `%APPDATA%` on Windows. If that file is absent, zmux uses its built-in defaults. Set `ZMUX_CONFIG` to select an explicit file. Version 1 configs must declare `opt.config_version = 1` as the first executable statement; earlier development APIs are not supported. `zmux config init` installs LuaLS settings, a writable example, and managed library sources; `zmux config check` validates the effective configuration without starting the Server. Canonical LuaLS definitions are in [`lua/zmux.lua`](lua/zmux.lua).

Live config reload is opt-in with `opt.live_reload = true`; `cmd.config.reload()` also requests a reload at runtime. `ConfigLoaded` runs after initial setup and each successful reload, `ClientLoaded` runs once at startup, and `PreAttach` is startup-only. Invalid edits leave the previous config active.

`require("module.name")` searches the config directory first; `import("./name")` resolves relative to the importing file. Bundled `fun`, `switch`, and `zmux.ui.*` modules are available to config code.

Key bindings use neovim-style notation: `cmd.key.bind("tw", function() cmd.tab.remove() end, { desc = "Close the focused tab" })`. Pass `nil` as the callback to unbind. Bindings use the prefix `opt.prefix_key` (default `<C-Space>`) and `opt.sequence_timeout_ms` (default 700; `0` disables the timeout). Recoverable callback errors appear as notifications and remain in notification history.

```lua
cmd.event.on("PreAttach", function()
    cmd.session.ui.pick()
end, { await = true })

cmd.event.on("ClientLoaded", function()
    -- Client state is available through g; ordinary runtime commands work here.
end)

cmd.event.on("PreAttach", function()
    cmd.pre_attach.workspace.create({
        working_directory = launch.working_directory,
        name = "review",
    })
end, { await = true })
```

`cmd.pre_attach` mirrors the domain command grammar before Client attachment. Headless scripts (`zmux run`) use the same option-table grammar with explicit ids; see the API reference for the complete matrix.

### Application logs

zmux appends normal operating messages and errors to `zmux.log`. The default location is `$XDG_STATE_HOME/zmux/zmux.log` (or `~/.local/state/zmux/zmux.log`) on Linux and other Unix-like systems, `~/Library/Logs/zmux/zmux.log` on macOS, and `%LOCALAPPDATA%/zmux/logs/zmux.log` on Windows. Set `ZMUX_LOG` to choose a different file. Detailed trace events and timings are separate and opt-in with `ZMUX_TRACE=1`; they go to `zmux-trace.log` beside the normal log, or to the path in `ZMUX_TRACE_LOG`.

### Style groups and themes

Each Client starts with the built-in `default` theme and named groups for native UI and the default Bars (`Bar`, `Bar.TabActive`, `Modal.Selected`, `Modal.Input`, `WhichKey.Border`, and others). Rust- and Lua-managed UI resolve these groups through the same per-Client registry. Set a UI style to `cmd.style.ref("GroupName")` to keep a live reference; changing the group updates existing elements on the next redraw.

Built-in groups are `Pty.Border`; `Bar`, `Bar.Tab`, `Bar.TabActive`, `Bar.Leader`, `Bar.LeaderIndicator`, `Bar.Status`, and `Bar.Error`; `Modal.Border`, `Modal.Background`, `Modal.Query`, `Modal.Selected`, `Modal.Input`, `Modal.Item`, and `Modal.Footer`; `WhichKey.Border`, `WhichKey.Background`, `WhichKey.Header`, `WhichKey.Prefix`, `WhichKey.Footer`, `WhichKey.Key`, and `WhichKey.Description`; and `Warning.Key` and `Warning.Reload`.

`cmd.style.create(name, definition)` creates or updates one active group. A property can be a literal color/boolean or `cmd.style.ref("OtherGroup")`, which reads that same property from the other group. Omitted properties resolve to neutral defaults. For example:

```lua
cmd.style.create("MyTab", { fg = "white", bg = "blue" })
cmd.style.create("MyActiveTab", {
    fg = cmd.style.ref("MyTab"),
    bg = "cyan",
    bold = true,
})
```

`cmd.style.define_theme(name, groups)` registers a named set of group definitions but does not switch to it. `cmd.style.apply_theme(name)` applies that set atomically; groups omitted by the theme keep their current definitions. Applying a theme does not remove custom groups. The built-in config binds `<prefix> th` to a fuzzy picker over `cmd.style.themes()`; custom configs can use the same `cmd.ui.pick` pattern.

```lua
cmd.style.define_theme("ocean", {
    ["Bar.TabActive"] = { fg = "black", bg = "#5fd7ff", bold = true },
    ["MyActiveTab"] = { fg = cmd.style.ref("Bar.TabActive") },
})

cmd.key.bind("tm", function()
    cmd.ui.pick.item(cmd.style.themes(), function(name)
        if name then cmd.style.apply_theme(name) end
    end)
end, { desc = "Choose a style theme" })
```

The PTY border can be customized with `opt.ui.pty.border` using a Ratatui border preset (`"plain"`, `"rounded"`, `"double"`, `"thick"`, and the dashed/quadrant variants), or disabled with `"none"`. Set `opt.ui.pty.border_style` to a style table or `cmd.style.ref("Pty.Border")` to change its color and modifiers. A borderless PTY uses the full panel area for terminal cells.

### Configurable UI Elements

Bars are retained UI Elements created with `cmd.ui.create({ type = "bar", position = "top", content = node, style = style, visible = true })` (use `position = "bottom"` for a bottom Bar). A Bar occupies one row, and at most two can be created at either edge; visible Bars reserve rows in creation order from the edge inward. Hiding a Bar releases its row. Bar content must fit within one row; attempting to create or update a Bar with taller content raises a Lua error. The Bar style fills its entire row, including empty cells, and is inherited by descendant Text nodes. A child inline style overrides only the fields it specifies; use `remove = { "bold" }` to remove an inherited inline modifier. A style-group reference resolves dynamically. A Bar handle can replace its root content with `bar.set("content", node)`, update its style with `bar.set("style", style)`, and control visibility with `bar.set("visible", bool)`, `show()`, `hide()`, or `toggle()`.

`ui.slices({ slices = N, items = { { index = 1, width = 4, content = child } } })` divides its allocated width into N proportional slices. `index` is one-based; each item's `width` is its number of consecutive slices. Gaps are allowed, but ranges cannot overlap or exceed N. Extra terminal columns are distributed proportionally across slices, and each child is clipped to its assigned range. `ui.align({ content = child, horizontal = "left"|"center"|"right", fill = true, style = style })` positions its child within the allocated area. In a `row`, `fill = true` makes Align claim the remaining width even when its content is narrower; it is false by default. The Align style paints the allocated area when `fill` is true, or only the child area when false, and is inherited by its descendants. Update these properties with `align.set("fill", bool)` and `align.set("style", style)`. Both are ordinary nestable Layout nodes; a row child can also use `size = "fill"` to request remaining space.

UI Elements and `Text`, `row`, `column`, `slices`, and `align` Layout nodes can be created while loading config or inside runtime event, key, picker-completion, and focused-UI key callbacks. UI handles follow Lua reachability: an Element is disposed after its handle becomes unreachable and Lua collects it; hiding an Element does not release it. Layouts and Elements keep their attached child nodes alive, while a detached node remains reusable as long as Lua retains its handle. Keep a handle in a Lua variable or table for as long as you intend to use it. Text, Layout, Slices, and Align nodes accept an `events` list of `{ names, callback, options? }` tuples, where `names` is one event name or an array of names. `options` accepts the same scope keys as `cmd.event.on`, but not `await`. Each callback receives `(node, event)` and can mutate that node with `node.set(...)`. A callback can remove its own node, or any node inside a Layout or Slices, with `node.destroy()`: the node leaves its parent and its events stop, and later calls on the handle fail. Destroying an Align's content or an Element's content is refused; replace the content or hide the Element instead; global `cmd.event.on` handlers run before node-bound callbacks for the same event. For example:

```lua
local ui = cmd.ui
local style = cmd.style
local leader = ui.text({
    text = "",
    style = style.ref("Bar.Leader"),
    events = {
        { { "LeaderModeChanged", "ClientLoaded" }, function(self, event)
            self.set("text", global.leader_mode and "LEADER" or "")
        end },
    },
})
local indicator = ui.align({
    content = leader,
    horizontal = "right",
    style = style.ref("Bar.Leader"),
    events = {
        { { "LeaderModeChanged", "ClientLoaded" }, function(self, event)
            self.set("style", style.ref(global.leader_mode and "Bar.LeaderActive" or "Bar.Leader"))
        end },
    },
})
```

`row` and `column` keep their child-array first argument and accept an optional second options table, such as `ui.row(children, { events = { { "TabSelected", callback } } })`. The built-in Workspace Drawer has been removed; this minimal example creates a custom informational drawer:

```lua
local ui = cmd.ui
local status = ui.text({ text = "Ready" })
local drawer = ui.create({
    type = "drawer",
    side = "right",
    width = "auto",
    title = "Status",
    border = "rounded",
    content = ui.column({ status }),
    keys = {
        { key = "r", action = function(element, key)
            status.set("text", "Handled " .. key.key)
        end },
        { key = "q", action = function(element)
            element.hide()
        end },
    },
})

cmd.key.bind("ui", function()
    drawer.show()
    drawer.focus()
end, { desc = "Show status drawer" })
```

Runtime-created Elements need a retained Lua handle for as long as they should remain available. Assigning a replacement or `nil` makes the old handle eligible for Lua garbage collection; hiding an Element alone keeps it alive.

```lua
local active_dialog
cmd.event.on("WorkspaceChanged", function()
    if active_dialog then
        active_dialog.hide()
        active_dialog = nil
    end
    active_dialog = cmd.ui.create({
        type = "modal",
        content = cmd.ui.text({ text = g.active_workspace.name }),
        visible = true,
    })
end)
```

`Text`, `row`, and `column` constructors return handles. Layout children may be auto-sized, fixed in terminal cells, or set to `"fill"` to share remaining space equally. `ui.create` also supports `modal`, `popover`, `bottom_panel`, and `toast` alongside `drawer`. Modals center over the terminal panel, dim its background, take focus when shown, and capture keys until hidden; unhandled Escape dismisses them by default. A Popover is positioned by `x` and `y` cell offsets in that panel, clamps to fit, and also captures keys. A Bottom Panel overlays the bottom of the panel rather than reserving rows. Toasts are non-focusable and dismiss automatically after `duration` milliseconds (default 3000); positions are `top_right`, `top_center`, `bottom_right`, or `bottom_center`. All accept nested retained content, title, border, and border style.

For example, all four patterns use the same constructor and handle lifecycle:

```lua
local ui = cmd.ui
local dialog = ui.create({
    type = "modal",
    title = "Confirm",
    content = ui.column({ ui.text({ text = "Close this tab?" }) }),
    keys = {
        { key = "y", action = function(element)
            element.hide()
            cmd.tab.remove()
        end, desc = "Close this tab" },
    },
})
local menu = ui.create({
    type = "popover", x = 8, y = 2,
    content = ui.column({ ui.text({ text = "Actions" }) }),
})
local output = ui.create({
    type = "bottom_panel", height = 5,
    content = ui.column({ ui.text({ text = "Command output" }) }),
})
local notice = ui.create({
    type = "toast", position = "bottom_right", duration = 2500,
    content = ui.text({ text = "Saved" }),
})

cmd.key.bind("q", function()
    dialog.show() -- Modal and Popover focus automatically.
end)
cmd.key.bind("m", function() menu.show() end)
cmd.key.bind("o", function() output.show() end)
cmd.key.bind("s", function() notice.show() end)
```

Focusable UI Elements may provide direct `keys` bindings as an array of `{ key, action, desc? }` entries, an `on_key(element, key)` fallback for otherwise-unbound keys, and an `on_paste(element, text)` callback for a complete paste payload. `key` uses Neovim notation and must represent one direct key; `action(element, key)` runs when it is pressed. Direct bindings run before `on_key`. The callback's `key.key` is Neovim notation and `key.ctrl`, `key.alt`, and `key.shift` report modifiers; `key.text` is the printable character after Shift is applied, or `nil` for command keys such as Ctrl-I. Use `key.key` and the modifier fields for command combinations. Modal elements show a bottom key legend when at least one binding has a `desc`; entries without descriptions still work but do not appear in the legend. Replacing a `keys` array replaces all local bindings. A capturing Modal or Popover consumes unhandled keys and paste; non-capturing Elements can let unhandled paste reach the PTY. Paste while Leader mode is active is swallowed, and key input remains with the global sequence dispatcher. When the PTY is focused, paste is sent as text, wrapped in bracketed-paste markers only when the terminal application has enabled that mode. A no-op function consumes a local binding; omitting a key removes it. Setters such as `status.set("text", "Updated")` and `drawer.set("border", "double")` invalidate the retained UI and schedule a coalesced redraw.

UI Elements may also define `on_focus(element)`, `on_blur(element)`, `on_show(element)`, and `on_hide(element)` lifecycle callbacks, either in `cmd.ui.create` options or with `element.set("on_focus", callback)` (set a callback to `nil` to clear it). They run after the current Lua callback finishes and receive the Element handle. Hooks fire only on state transitions: initial `visible = true` counts as shown, showing a Modal or Popover fires `on_show` before `on_focus`, and hiding a focused Element fires `on_blur` before `on_hide`. When hiding a Modal or Popover restores focus to another Element, that Element receives `on_focus`. Bars and Toasts support `on_show` and `on_hide`, but cannot receive focus callbacks. Toast expiry fires `on_hide`.

List global bindings from the loaded configuration with `zmux keybinds`; use `--json` for pretty-printed JSON on stdout. Each entry includes its sequence and optional description, and the configured prefix is reported separately. Focus-scoped UI Element bindings are not included in this listing. This command loads the Lua config but does not connect to or start the Server.

## Tracing

Enable latency tracing without corrupting the TUI:

```sh
ZMUX_TRACE=1 cargo run
```

Trace output is written to `zmux-trace.log`; set `ZMUX_TRACE_LOG` to choose another path. Remote access is deferred; see [`docs/remote-access.md`](docs/remote-access.md).
