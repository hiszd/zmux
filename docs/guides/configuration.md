# Lua configuration

The default user config is `zmux/zmux.lua` under the platform config directory:

- `$XDG_CONFIG_HOME` (or `~/.config`) on Linux and other Unix-like systems.
- `~/Library/Application Support` on macOS.
- `%APPDATA%` on Windows.

Set `ZMUX_CONFIG` to select an explicit file. If that file is absent, zmux uses its built-in defaults. `zmux config init` installs LuaLS settings, managed library sources, and — only if no `zmux.lua` exists in the config directory yet — an example config tree (`zmux.lua`, `opts.lua`, `keybinds.lua`, `ui/`); `zmux config check` validates the effective configuration without starting the Server.

A version 1 config must declare `opt.config_version = 1` as its first executable statement. Earlier development APIs are not supported. `zmux.config_api_version` reports the supported version; `zmux.version` reports the program release and is unrelated.

```lua
opt.config_version = 1
opt.prefix_key = "<C-Space>"
opt.sequence_timeout_ms = 700
```

See [configuration options](../reference/config-options.md) for every `opt.*` value and its default.

## Modules and globals

`require("module.name")` searches the config directory first. `import("./name")` resolves relative to the importing file. Bundled `fun`, `switch`, and `zmux.ui.*` modules are available to config code.

The Lua globals are `cmd` (commands and overridable defaults), `opt`, `g`/`global` (the read-only server-authoritative snapshot), `args`, `launch`, `zmux`, `import`, and `inf` (reserved). Detailed availability depends on the execution context; see the [Lua API reference](../lua-api.md#execution-contexts).

## Events and reload

`ConfigLoaded` runs after initial setup and each successful reload, `ClientLoaded` runs once at startup, and `PreAttach` is startup-only. Invalid edits leave the previous config active. Live reload is opt-in with `opt.live_reload = true`; `cmd.config.reload()` also requests a reload at runtime.

```lua
cmd.event.on("PreAttach", function()
    cmd.session.ui.pick()
end, { await = true })

cmd.event.on("ClientLoaded", function()
    -- Client state is available through g; ordinary runtime commands work here.
end)
```

`cmd.pre_attach` mirrors the domain command grammar before Client attachment. Headless scripts (`zmux run`) use the same option-table grammar with explicit ids. See [events](../reference/events.md) for names, fields, scopes, and ordering.

## Keys

Bindings use Neovim-style notation and are entered after `opt.prefix_key`. Literal printable characters are separate keys, so `"tw"` means `t`, then `w`. Named and modified keys use forms such as `<C-c>`, `<M-x>`, `<S-Up>`, `<CR>`, `<Esc>`, and `<F1>`.

```lua
cmd.key.bind("tw", function() cmd.tab.remove() end, { desc = "Close the focused tab" })
cmd.key.bind("tw", nil) -- unbind
```

`opt.sequence_timeout_ms` defaults to 700; `0` disables automatic sequence timeouts. Recoverable callback errors appear as notifications and remain in notification history. List global bindings from the loaded configuration with `zmux keybinds`, or use `zmux keybinds --json` for pretty-printed JSON. Focus-scoped UI Element bindings are not included. See the [keybind system](../architecture/keybind-system.md) for dispatch details.

## Styles and the PTY border

Each Client starts with the built-in `default` theme, which contains named colors and style groups for native UI and the default Bars. Set a UI style to `cmd.style.ref("GroupName")` to keep a live reference; changing the group updates existing elements on the next redraw.

The default colors include the builtin ANSI names (`reset`, `black`, `red`, `green`, `yellow`, `blue`, `magenta`, `cyan`, `gray`/`grey`, `dark_gray`/`dark_grey`, `white`) and these semantic roles: `primary`, `secondary`, `accent`, `background`, `foreground`, `muted`, `success`, `warning`, `error`, `info`, `highlight`, and `disabled`. Roles and color names share one namespace; users may define more, and builtin names may be overridden.

The `reset` color is the default background. Cells that have no background set, PTY cells that use the terminal's default background, and the areas cleared behind UI elements all use the resolved `reset` color. With the builtin value (`Color::Reset`), those cells show the host terminal's background instead.

```lua
cmd.style.create("MyTab", { fg = "white", bg = "blue" })
cmd.style.create("MyActiveTab", {
    fg = cmd.style.ref("MyTab"),
    bg = "cyan",
    bold = true,
})

-- First table: colors and roles. Second table: style groups.
cmd.style.define_theme("ocean", {
    primary = "#6dd6c7",
    muted = "#8fb3cf",
    surface = "#10283f", -- user-defined color name
}, {
    ["Bar.TabActive"] = { fg = "background", bg = "primary", bold = true },
    Bar = { fg = "foreground", bg = "surface" },
    ["MyActiveTab"] = { fg = cmd.style.ref("Bar.TabActive") },
})

cmd.style.apply_theme("ocean")
```

`cmd.style.create(name, definition)` creates or updates one active group. A color property can be a name from the active palette, a `#rrggbb` value, or a palette index; booleans and `cmd.style.ref("OtherGroup")` still reference the same property in another group.

`cmd.style.define_theme(name, colors, groups)` creates a theme, or field-level merges into an existing theme with that name. Only supplied fields change; there is no removal. It does not switch themes unless the named theme is already active, in which case the change is applied immediately. `apply_theme` applies a registered theme atomically; groups it omits keep their current definitions, and custom groups are not removed. Color references resolve first in the active theme, then in `default`, then to builtin values, so redefining a default color updates themes that fall back to it.

Invalid definitions are caught when the theme is defined. They emit a warn-level log entry and interface notification; the field keeps its previous value, then the builtin value, or is skipped when neither exists. The built-in config binds `<prefix> th` to a fuzzy picker over `cmd.style.themes()`.

Set `opt.ui.pty.border` to a Ratatui border preset (`"plain"`, `"rounded"`, `"double"`, `"thick"`, dashed/quadrant variants) or `"none"`. Set `opt.ui.pty.border_style` to a style table or `cmd.style.ref("Pty.Border")`. A borderless PTY uses the full panel area for terminal cells.

## Logs

zmux appends normal operating messages and errors to `zmux.log`. The default location is `$XDG_STATE_HOME/zmux/zmux.log` (or `~/.local/state/zmux/zmux.log`) on Linux and other Unix-like systems, `~/Library/Logs/zmux/zmux.log` on macOS, and `%LOCALAPPDATA%/zmux/logs/zmux.log` on Windows. Set `ZMUX_LOG` to choose a different file.

Detailed trace events and timings are opt-in with `ZMUX_TRACE=1`; they go to `zmux-trace.log` beside the normal log, or to the path in `ZMUX_TRACE_LOG`. Client and background Server share the same log settings. Avoid `println!` and `eprintln!` in interactive paths: output can corrupt the rendered screen; use the `Trace` API instead.
