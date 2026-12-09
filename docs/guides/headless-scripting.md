# Headless scripting

`zmux run` executes a Lua script against the Server without starting or affecting a TUI Client.

```sh
zmux run [--socket NAME] [--path DIRECTORY] SCRIPT.lua [SCRIPT_ARGS...]
zmux run [--socket NAME] [--path DIRECTORY] --string SOURCE [SCRIPT_ARGS...]
```

- `--socket NAME` selects the same named Server instance used by other commands.
- `--path DIRECTORY` supplies the launch directory used when a script creates a Session. Without it, the process working directory is used.
- Options precede the source. Arguments after a file path or `--string` source are available in `args[1]`, `args[2]`, and so on.
- `zmux.lua` is not loaded. The script runs in a clean Lua environment containing `args`, `cmd`, and a minimal `g` with `mode = "headless"` and `last_error`.

Headless exposes only Server-owned commands: `cmd.session`, `cmd.workspace`, `cmd.tab`, and `cmd.server`. There is no UI, style registry, key binding, event subscription, `opt`, or `launch` snapshot.

## Command grammar

Every domain command takes a single options table. Targets are explicit stable decimal-string ids from `g` or `list`:

- `id` — the command's primary target.
- `session` / `workspace` — parent ids for child domains.
- `name` — a user-facing name. Names cannot contain `:`.
- `index` — one-based Tab position.
- `callback` — optional creation callback receiving the new id.

Omitted `update` fields stay unchanged; `name = ""` clears a custom name. `cmd.session.focus` accepts `{ id = ... }` or `{ name = ... }`. Commands execute synchronously in FIFO order, and `list` returns a plain table directly.

`cmd.tab.create` and `cmd.workspace.create` are background by default: they never change the active Workspace or Tab, so headless work cannot steal a user's focus. Pass `focus = true` to make the created Tab/Workspace active (the pre-existing behaviour), or focus it afterwards with `cmd.tab.focus`/`cmd.workspace.focus`.

```lua
local session_id
cmd.session.create({
    name = "project",
    workspace_name = "main",
    callback = function(id) session_id = id end,
})

local sessions = cmd.session.list()
print(#sessions, sessions[1].id, sessions[1].name)

local workspaces = cmd.workspace.list({ session = session_id })
for _, workspace in ipairs(workspaces) do
    print(workspace.id, workspace.name, workspace.working_directory)
end

local workspace_id
cmd.workspace.create({
    session = session_id,
    name = "docs",
    working_directory = "/work/docs",
    callback = function(id) workspace_id = id end,
})
cmd.tab.create({ workspace = workspace_id, name = "build" })
cmd.tab.list({ workspace = workspace_id })
cmd.server.stop()
```

Command Tabs (created with `command = { ... }`) are retained after exit — up to 10 exited Tabs per Workspace, FIFO — so scripts can wait on them and read their output:

```lua
local tab_id
cmd.tab.create({
  workspace = workspace_id,
  command = { "make", "test" },
  callback = function(id) tab_id = id end,
})
local result = cmd.tab.wait({ id = tab_id, workspace = workspace_id, timeout_ms = 600000 })
print("exit code:", result.exit_code)
local capture = cmd.tab.capture({ id = tab_id, trim = true })
print(capture.text)
```

`cmd.tab.send({ id = ..., text = ..., submit = true })` pastes and presses Enter as one unit; `cmd.tab.send_key({ id = ..., keys = { "ctrl+c" } })` sends named keys. The CLI equivalents are `zmux tab create/capture/wait/send/send-key` — see [Agents](agents.md) for the full loop.

Passing a callback to `list`, using positional arguments, or passing a Session name as a `session` parent id are version-0 patterns and are not supported. See the [Lua API reference](../lua-api.md#headless-and-preattach) for all option shapes.

## Output channels

Warnings report a request that succeeded without changing state, such as focusing `last` with no previous item. They go to stdout and exit zero. Errors report failed requests; they go to stderr and produce a nonzero exit status. Recoverable errors are also written to the application log; see [configuration](configuration.md#logs).

## Examples

```sh
zmux run --socket project --path /work/project scripts/setup.lua first-arg
zmux run --socket project --string 'local s = cmd.session.list(); print(#s)'
```
