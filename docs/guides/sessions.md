# Sessions and Workspaces

This guide describes the runtime model users interact with. See the [README](../../README.md) for command examples and [terminology](../reference/terminology.md) for the canonical vocabulary.

## Ownership and lifecycle

- The background **Server** owns Sessions, Workspaces, Tabs, PTYs, and terminal state.
- A **Session** is a named collection of one or more Workspaces. Its active Workspace and each Workspace's active Tab are shared by all attached Clients and resume after detach or switching away.
- A **Workspace** groups Tabs and has a working directory used as the starting directory for new Tabs. Its directory changes through Workspace UI; a shell's `cd` does not change it.
- A **Tab** is exactly one PTY-backed terminal. It may have an optional custom name; otherwise the Bar shows the foreground process name, or only the index.

A Session name may be supplied explicitly with `zmux new NAME`. Without a name, zmux derives one from the launch directory basename and adds a numeric suffix when that name is already in use. Renaming a Session does not change its stable numeric id.

The Server starts automatically and stays alive while Sessions exist, even when no Clients are attached. Detaching closes only the Client. Stopping the Server destroys every Session and its terminal processes; Sessions are not restored after a restart.

Closing a Workspace's last Tab closes that Workspace. Closing a Session's last Workspace closes the Session. Attached Clients of a killed Session move to the next Session in creation order, wrapping to the oldest remaining Session, or close if none remains.

## PTY geometry

A Tab has one PTY geometry at a time. The Server uses the maximum usable pane rows and columns independently across the Clients attached to that Session, recomputing on attach, detach, and resize. It retains the last geometry while no Clients are attached.

Each Client renders the shared screen in its own viewport: smaller viewports clip content, and larger ones leave unused cells. This is projection, not per-Client shell reflow or glyph scaling. Client-local overlays, including Drawers, never resize a PTY. See [ADR 0002](../adr/0002-shared-pty-sizing.md).

## Workspace and Session UI

There is no built-in Workspace Drawer. Navigation remains available through Lua-bound commands such as `cmd.workspace.next()` and `cmd.workspace.previous()`, and custom navigation UI can be built with [UI Elements](ui-elements.md).

Workspace and Session dialogs are overridable Lua defaults under `cmd.workspace.ui.*`, `cmd.session.ui.*`, and `cmd.tab.ui.*`. A runtime callback can also create a Session and switch the current Client to it:

```lua
cmd.key.bind("sn", function()
    cmd.session.create({ name = "review", workspace_name = "main" })
end, { desc = "Create a review session" })
```

Omit `name` to derive it from `working_directory` (or the active Workspace directory). An explicit duplicate name is an error.

For the full command contract and result shapes, see the [Lua API reference](../lua-api.md).
