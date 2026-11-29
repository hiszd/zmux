# Server/client contract

Status: The domain and lifecycle behavior is current; the wire protocol is implemented as a versioned, framed local stream and may evolve with its protocol version. Return to the [documentation index](../README.md).

## Ownership

- The background Server owns live Sessions, Workspaces, Tabs, PTYs, terminal state, and Session names.
- A Session contains one or more Workspaces. A Workspace has a working directory and Tabs; new Tabs start there. A Tab's shell changing directories does not update the Workspace directory.
- Active Workspace and active Tab selections are Session state shared by attached Clients. A Session retains its active Workspace while detached or switched away from; each Workspace retains its active Tab. Switching back resumes the previous selection.
- Each Client owns its terminal, viewport, Lua configuration, and local presentation state such as UI Element visibility/focus and modal state.
- Lua `g`/`global` values are read-only snapshots of Server-owned state. `cmd` operations send requests to the Server.

## Connection and lifecycle

- A Client launch without a Session name creates a new Session containing one Workspace at the launch working directory and one initial Tab. The Session and Workspace both default to the directory basename, with a numeric suffix when that name is already in use.
- `new NAME` attaches to an existing Session or creates the named Session when it does not exist. `new NAME --strict` fails if the Session already exists. `attach NAME` requires the Session to exist; `--socket NAME` selects an independent Server instance.
- The Client auto-starts the Server in the background. Detach closes only the Client; Sessions remain alive. Stop-server closes all Clients, destroys every Session, and ends the Server. Sessions do not survive restart.
- Closing a Workspace's last Tab closes the Workspace; closing a Session's last Workspace closes the Session. Attached Clients move to the next Session in creation order (wrapping to the oldest remaining Session) or close when no Session remains. The Server exits when its final Session closes.

## IPC

- The shared `interprocess` local-socket stream adapter maps to Unix-domain sockets and Windows named pipes. Unix sockets use a private directory under `$XDG_RUNTIME_DIR`; if it is missing or unusable, zmux warns and uses a private per-user directory under the system temporary directory. Named socket instances are independent.
- Messages are versioned and framed as a four-byte big-endian length followed by a `bincode` payload. Frames are capped at 64 MiB. Each connection carries Client requests, matching replies, and ordered Server updates.
- The initial handshake supplies the optional Session name, launch directory, and Client usable viewport. No target creates a Session; a target attaches to it.
- The Server broadcasts authoritative Session snapshots and PTY output, including replay/snapshot data for attaching Clients. Clients maintain their terminal view from that data and render it in their local viewport.

## Shared PTY sizing

A Tab has one PTY geometry at a time. The Server uses the maximum usable pane rows and columns independently among Clients attached to that Session, recomputing on attach, detach, and resize. It keeps the last size while no Clients are attached. Each Client renders the shared screen in its own viewport; smaller views may clip content and larger views may have unused cells. This is projection, not true scaling or per-client shell reflow. Client-only overlays, including configurable Drawers, never affect PTY dimensions. See [ADR 0002](../adr/0002-shared-pty-sizing.md).

## Workspace and picker interactions

- There is no built-in Workspace Drawer. Workspace navigation is exposed through Lua-bound Workspace commands; custom client-local UI may display and interact with Workspace data.
- Workspace creation/editing uses overridable default Lua dialogs at `cmd.workspace.ui.create()` and `cmd.workspace.ui.edit()`, composed from `cmd.ui.pick.dir`. A blank edit name preserves the current name; an omitted create name uses the Server default. Creating a Workspace starts one Tab in the selected directory and activates it. Editing the directory changes only the Workspace default; existing shells keep their current directories.
- `cmd.ui.pick.item` fuzzy-filters a supplied list and accepts `{ title = ..., query = ... }` (defaults `"Choose"` and an empty query); `cmd.ui.pick.file` and `cmd.ui.pick.dir` navigate the filesystem and accept optional `{ show_hidden = ..., query = ... }`. `query` prefills the editable fuzzy input when the picker opens, and path-picker navigation clears it. `<C-h>` toggles hidden entries in path pickers; the state resets for each invocation. Each picker invokes its callback with a selected item/path or `nil` on Escape.
- Focused UI key callbacks receive both canonical `key.key` notation and optional printable `key.text`, with Ctrl/Alt command keys remaining distinguishable through `key.key` and the modifier fields.
- Key bindings use neovim-style key notation and Lua callbacks, with sequences after the configured prefix. `cmd.key.bind(sequence, callback, { desc = ... })` binds; `cmd.key.bind(sequence, nil)` unbinds. Sequence timeout defaults to 700 ms. A bottom-anchored full-width popup shows available continuations; unbound sequences and callback failures are shown briefly in yellow.
