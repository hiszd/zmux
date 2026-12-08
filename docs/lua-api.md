# Lua configuration API (version 1)

Version 1 is the current Lua configuration API. Configs written for earlier development versions are not supported; rewrite them against this reference. Every user config must start with:

```lua
opt.config_version = 1
```

`zmux.config_api_version` reports the same number. `zmux.version` reports the program release and is unrelated.

## Execution contexts

| Context | When | State | Command rules |
|---|---|---|---|
| **Config load** | Evaluating `zmux.lua` / `config check` | `opt`, `cmd.key`, `cmd.event`, UI constructors, `args`, `launch`; `g` is not yet populated | Declaration only. `cmd.key.bind` is available here; domain commands are not. |
| **TUI runtime** | Key, event, picker, and focused-UI callbacks after attachment | Full `g` snapshot | Omitted ids resolve to the active Session/Workspace/Tab. Commands queue and apply after the callback. |
| **PreAttach** | TUI initialized, Client not yet attached | `launch`, `args`, UI, session summaries; no `g` snapshot | `cmd.pre_attach.*` mirrors the domain verbs. Targets are explicit, except Session operations may use the launched Session. Server requests are applied before the handler continues. |
| **Headless** | `zmux run` script, no TUI and no user config | `cmd.session/workspace/tab/server`, `args`, minimal `g` with `mode = "headless"` and `last_error` | Explicit parent/target ids are required. Every command is a synchronous Server request; `list` returns a table directly. |

`cmd.pre_attach` and headless are separate surfaces because their transport and available state differ. Their verbs and option shapes match TUI runtime wherever the context permits.

## Globals

| Global | Purpose |
|---|---|
| `cmd` | Commands and overridable Lua defaults |
| `opt` | Configuration values; declared before use |
| `g` / `global` | Same read-only server-authoritative snapshot; aliases |
| `args` | Raw command-line arguments, one-based |
| `launch` | Resolved startup target and settings |
| `zmux` | `version` and `config_api_version` |
| `import` | Module loader with `./` relative resolution |
| `inf` | Reserved; currently empty |

## Command grammar

Every domain command takes a single options table. In TUI runtime, `id` and parent keys may be omitted to use the active entity. In PreAttach and headless, targets are required unless the mode supplies a launch default.

- `id` — the command's primary target, a stable decimal-string id from `g` or `list`.
- `session` / `workspace` — parent ids for child domains. These keys hold **ids only**.
- `name` — a user-facing name. Only `cmd.session.focus` accepts a name as a selector.
- `index` — one-based Tab position.
- `callback` — optional creation callback receiving the new id after success.

Option keys omitted from an `update` leave the field unchanged. `name = ""` clears a custom/explicit name.

## Domain commands

### Session

```lua
cmd.session.create({ name = "review", workspace_name = "main", callback = fn })
cmd.session.list()
cmd.session.update({ id = "7", name = "renamed" })
cmd.session.remove({ id = "7" })       -- omit table/id for the active Session
cmd.session.focus({ id = "7" })        -- or { name = "review" }
cmd.session.last()                     -- TUI only; previous Session is Client-local

cmd.session.ui.create()
cmd.session.ui.edit()
cmd.session.ui.pick()
cmd.session.ui.pick(nil, { query = "work" }) -- prefill the fuzzy Session picker
```

Omitting `name` derives the Session name from `working_directory` (or the active Workspace directory), with a numeric suffix when that name is already used.

### Workspace

```lua
cmd.workspace.create({
  session = "7",                       -- omit for the active Session in TUI
  name = "docs",
  working_directory = "/work/docs",
  callback = fn,
})
cmd.workspace.list({ session = "7" })  -- omit table for the active Session
cmd.workspace.update({ id = "12", name = "docs", working_directory = "/work/docs" })
cmd.workspace.remove({ id = "12" })    -- omit table/id for the active Workspace
cmd.workspace.focus({ id = "12" })
cmd.workspace.last()
cmd.workspace.next()
cmd.workspace.previous()

cmd.workspace.ui.create()
cmd.workspace.ui.edit()
cmd.workspace.ui.pick()
```

### Tab

```lua
cmd.tab.create({ workspace = "12", name = "build", callback = fn })
cmd.tab.create({ workspace = "12", command = { "make", "test" }, callback = fn })
cmd.tab.list({ workspace = "12" })    -- omit table for the active Workspace
cmd.tab.update({ id = "22", name = "build", index = 2 })
cmd.tab.remove({ id = "22" })         -- omit table/id for the active Tab
cmd.tab.send({ id = "22", text = "cargo test\n" })  -- TUI: omit id for the active Tab
cmd.tab.send({ id = "22", text = "cargo test", submit = true })
cmd.tab.send_key({ id = "22", keys = { "enter" } })
cmd.tab.capture({ id = "22", trim = true })  -- headless only
cmd.tab.wait({ id = "22", workspace = "12", timeout_ms = 30000 })  -- headless only
cmd.tab.focus({ id = "22" })          -- or { index = 2 }
cmd.tab.last()
cmd.tab.next()
cmd.tab.previous()

cmd.tab.ui.edit()
```

`command` in `create` runs that command in the new Tab instead of a shell (first item is the program; no shell parses it). Command Tabs are retained after exit — up to 10 exited Tabs per Workspace, FIFO by creation — so their exit code and output remain inspectable; shell Tabs close when the shell exits. See [Agents](guides/agents.md).

`cmd.tab.update` replaces the former `rename` and `move`. An index held by another Tab swaps the two. `cmd.workspace.update` replaces the former directory rename and `setcwd`.

`cmd.tab.send` writes raw text to a Tab's PTY, including background Tabs, without blocking the caller. Each `\n` is sent as Enter. With `submit = true`, the text and Enter are queued as one unit (one trailing newline is dropped first, so a piped line is submitted once). Text is written in call order. The Server holds at most 64 KiB of unwritten text across all Tabs; a call that would exceed that is rejected whole and nothing from it is queued. Success means the text was queued, not that the program read it. Sending to a Tab whose process has exited produces a warning and queues nothing. Keystrokes and queued text take the same PTY writer lock, so each waits for the other to finish. `cmd.tab.send` is available in TUI runtime and headless, not PreAttach.

`cmd.tab.send_key` queues named key presses (`enter`, `ctrl+c`, `shift+left`; modifiers `ctrl`, `alt`, `shift`, `cmd` joined with `+`). Printable keys use a US layout; use `send` when exact text matters.

`cmd.tab.capture` (headless only) returns `{ text, rows, columns, exit_code }` — the Tab's screen and scrollback as plain text. `trim` removes trailing blank lines; `unwrap` joins soft-wrapped lines. It works on both running and retained exited Tabs.

`cmd.tab.wait` (headless only) blocks until the Tab's process exits and returns `{ exit_code }`. It polls the Workspace's Tab list at 100 ms. `workspace` is required; `timeout_ms` gives up with an error after that many milliseconds (omit to wait forever). If the Tab disappears first, it errors.

`next`, `previous`, and every `ui.*` function are **Lua defaults** in `lua/defaults.lua`. Configs may replace them.

## List results

`list` is synchronous in all contexts and returns a plain array.

```lua
-- cmd.session.list()
{
  { id = "7", name = "project", workspace_count = 2, tab_count = 5 },
}

-- cmd.workspace.list()
{
  { id = "12", name = "main", working_directory = "/work/project", selected = true },
}

-- cmd.tab.list()
{
  { id = "21", process = "fish", directory = "/work/project", selected = false },
  { id = "22", name = "build", process = "cargo", directory = "/work/project", exit_code = 3,
    program_status = { state = "done", app = "cargo" }, selected = true },
}
```

Optional fields are omitted when unknown: `name` for unnamed Tabs, `process`/`directory` when not detected, `exit_code` while running, `program_status` until the program reports one through OSC 7501. `cmd.session.list()` returns the Sessions currently on the Server in every context. In TUI runtime, `workspace.list()` and `tab.list()` read the latest Client snapshot, so commands queued in the same callback are reflected after the next server state event; in PreAttach and headless they are explicit Server requests.

## Events

Use `cmd.event.on(names, callback, options)`. Names are UpperCamelCase; scopes are stable ids in `options.session`, `options.workspace`, and `options.tab`. For the full list of names, fields, and ordering, see the [events reference](reference/events.md).

Field-change events are granular:

| Change | Event |
|---|---|
| Session name | `SessionRenamed` |
| Workspace name | `WorkspaceRenamed` |
| Workspace directory | `WorkspaceDirectoryChanged` |
| Tab name | `TabRenamed` |
| Tab index | `TabIndexChanged` |

`SessionChanged`, `WorkspaceChanged`, and `TabSelected` mean the active selection changed, not that fields changed. `Created`/`Closed` report lifecycle; `TerminalInfoChanged` reports process/directory changes observed from the shell; `TabProgramStatusChanged` carries the program's new OSC 7501 `program_status` (or nil when cleared).

Only fields that actually changed emit events. A swap emits one `TabIndexChanged` per moved Tab.

## Facilities

- `cmd.key.bind(sequence, callback, { desc })` — config-load only; pass `nil` to unbind.
- `cmd.event.on(names, callback, options)` — config load or runtime callbacks; returns `{ unsubscribe = fn }`.
- `cmd.ui.*` — generic UI toolkit: `create`, `text`, `row`, `column`, `slices`, `align`, `pick.*`, `notify`, `show_notifications`, `input`, `redraw`.
- `cmd.style.*` — style groups and themes.
- `cmd.fs.*` — directory reads and parent lookup.
- `cmd.util.merge` — table merge helper.
- `cmd.config.reload()` — TUI runtime only.
- `cmd.client.detach()` — TUI runtime only.
- `cmd.server.stop()` — TUI runtime and headless.

### Input modal

`cmd.ui.input(options, callback)` opens a single-line text Modal. `options` accepts `title`, `prompt`, `value`, `placeholder`, and `keys`. `keys` uses the same entry shape as Modal `keys`; those entries are appended after the built-in `<CR>`, `<Esc>`, and `<BS>` bindings. Entries with `desc` appear in the Modal's bottom legend; entries without one stay active but are hidden. A later entry with the same normalized key overrides the earlier binding, emits a warning, and keeps the earlier legend position. Enter calls back with the text, including an empty string; Escape calls back with `nil` unless overridden.

### Pickers

`cmd.ui.pick.item(items, callback, options?)` opens a generic fuzzy picker over item labels. `options.title` defaults to `"Choose"`; `options.query` prefills the editable query once when the picker opens.

`cmd.ui.pick.file(start_path, callback, options?)` and `cmd.ui.pick.dir(start_path, callback, options?)` navigate from an absolute directory and call back with the selected path or `nil` on Escape. Press `<C-h>` to toggle hidden entries: the directory picker shows hidden directories, while the file picker shows hidden files and directories. `options.show_hidden` sets the initial state for that invocation only; hidden mode is off again the next time a path picker opens. `options.query` prefills the fuzzy query for the current directory, and navigating into a directory resets it. The fuzzy query is preserved across toggles.

## Headless and PreAttach

The same grammar applies with explicit targets:

```lua
-- headless
cmd.session.list()
cmd.workspace.list({ session = "7" })
cmd.tab.list({ workspace = "12" })
cmd.workspace.update({ id = "12", working_directory = "/work/docs" })

-- PreAttach
cmd.pre_attach.session.update({ name = "startup" })
cmd.pre_attach.workspace.create({ name = "review", working_directory = "/tmp/review", callback = fn })
cmd.pre_attach.tab.create({ workspace = id, name = "shell" })
```

Headless has no UI, `opt`, `launch`, or domain snapshot; its `g` contains only `mode` and `last_error`. In headless, `cmd.tab.capture` and `cmd.tab.wait` are available in addition to the verbs above (see [Agents](guides/agents.md)); `cmd.tab.send_key` is TUI and headless only. PreAttach has UI and `launch` but no attached Client, so it cannot focus/detach a Client or use Client-local history. `launch.picker_query` holds the query passed to `list --attach`, and the built-in Session picker reads the same value after hooks run.

## Version policy

Additive changes do not change the version. Renames, removals, changed signatures, or changed event meaning require a new config API version. Lua-provided defaults may be replaced freely, but Rust must not call undocumented internal hooks.

Typed LuaLS definitions live in [`lua/zmux.lua`](../lua/zmux.lua). Implementation-specific command-context details live in [`architecture/lua-command-contexts.md`](architecture/lua-command-contexts.md). Return to the [documentation index](README.md).
