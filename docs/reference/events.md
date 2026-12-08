# Events

`cmd.event.on(names, callback, options)` registers a Lua callback for one event name or an array of names. `options` accepts `session`, `workspace`, and `tab` scope ids; `await` is available only for `PreAttach` handlers. The call returns `{ unsubscribe = fn }`.

Event names are UpperCamelCase. `SessionChanged`, `WorkspaceChanged`, and `TabSelected` mean the active selection changed — not that a field was edited. `Created`/`Closed` report lifecycle changes; `SessionRenamed`, `WorkspaceRenamed`, `WorkspaceDirectoryChanged`, `TabRenamed`, and `TabIndexChanged` report specific field changes. Only fields that actually changed emit events; a Tab index swap emits one `TabIndexChanged` per moved Tab.

## Event names

| Group | Events |
|---|---|
| Startup | `ConfigLoaded`, `ClientLoaded`, `PreAttach` |
| Session | `SessionCreated`, `SessionChanged`, `SessionClosed`, `SessionRenamed` |
| Workspace | `WorkspaceCreated`, `WorkspaceClosed`, `WorkspaceChanged`, `WorkspaceRenamed`, `WorkspaceDirectoryChanged` |
| Tab | `TabCreated`, `TabClosed`, `TabSelected`, `TabRenamed`, `TabIndexChanged`, `TabProgramStatusChanged` |
| Client and UI | `LeaderModeChanged`, `LastErrorChanged`, `TerminalInfoChanged`, `TerminalResized`, `ProcessExited` |

`ConfigLoaded` runs after initial setup and each successful reload. `ClientLoaded` runs once at startup. `PreAttach` is startup-only and runs before the Client attaches.

## Common fields

Every event has a `name`. The following optional fields are present when relevant:

| Field | Meaning |
|---|---|
| `session_number`, `session_id` | Affected Session. `session_number` is the legacy name for the user-facing Session name. |
| `workspace_id`, `workspace_index`, `previous_workspace_id` | Affected Workspace and its position or previous selection. |
| `workspace_name`, `workspace_directory` | New values for `WorkspaceRenamed` and `WorkspaceDirectoryChanged`. |
| `tab_id`, `index`, `previous_index` | Affected Tab and its current or previous one-based position. |
| `tab_name` | New name for `TabRenamed`. |
| `process`, `directory` | Foreground process name and directory for `TerminalInfoChanged`. |
| `exit_code` | Process exit code for `ProcessExited` when available. |
| `program_status` | Program status report for `TabProgramStatusChanged` (`{state, app, kind, message}`), or nil when the program cleared it. |
| `rows`, `columns` | New terminal dimensions for `TerminalResized`. |
| `active` | New leader-mode state for `LeaderModeChanged`. |

Typed declarations are in [`lua/zmux.lua`](../../lua/zmux.lua) under `ZmuxEventName` and `ZmuxEvent`.

## Ordering

Global `cmd.event.on` handlers run before node-bound callbacks for the same event. UI node events accept the same scope keys but not `await`; see [UI Elements](../guides/ui-elements.md#node-events). Lua-provided defaults may be replaced freely; Rust must not call undocumented internal hooks.
