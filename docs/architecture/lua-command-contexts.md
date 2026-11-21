# Lua command contexts

This note is for maintainers. The user-facing contract is [`docs/lua-api.md`](../lua-api.md). Return to the [documentation index](../README.md).

There are three command surfaces (TUI runtime, PreAttach, and headless) plus a config-load declaration phase:

1. **Config load** evaluates the user chunk and installed Lua defaults. Rust registers the primitive tables in `src/lua/config.rs`; `lua/defaults.lua` installs overridable helpers. No Server commands run here. `cmd.key.bind` is restricted to this phase.
2. **TUI runtime** runs from key/event/UI callbacks after attachment. Domain mutations are queued in `RuntimeCommand` and applied by `execute_runtime_commands` in `src/client/event_loop.rs` after the callback returns. `g` is rebuilt by `sync_state` before redraw and event dispatch, so implicit target resolution reads the latest Client-known state. `cmd.session.list()` is the exception: it queries the Server through the runtime endpoint so Session pickers never depend on a startup cache.
3. **PreAttach** runs with an initialized TUI but before attachment. `cmd.pre_attach.*` uses `HeadlessRequest` over a fresh connection per call. Mutation requests are applied synchronously; `RuntimeCommand::PreAttachServer` callbacks may enqueue further requests. The same runtime endpoint is available to Lua for the duration of the Client process so `list` can return immediately.
4. **Headless** runs a clean Lua script with no config, UI, or domain snapshot; `g` contains only `mode` and `last_error`. Since version 1 it connects before evaluating the script and executes each command synchronously; `list` returns a Lua table directly and errors surface at the call site.

## Why the surfaces differ

- TUI can infer targets from `g`; headless cannot.
- PreAttach has `launch.session` but no attached Client, so it cannot perform client-local focus, `last` Session history, or detach.
- Headless has no UI, style registry, key bindings, or event subscriptions.
- PreAttach mutations must be visible to the Server before the Client attaches; they cannot be deferred with ordinary runtime commands.

The grammar stays identical: one options table, `id` for the primary target, `session`/`workspace` for parents, and explicit ids outside TUI runtime.

## Implementation map

- Registration and target resolution: `src/lua/config.rs`
- Lua defaults and overridable helpers: `lua/defaults.lua`
- TUI command dispatch: `src/client/event_loop.rs`
- Headless executor: `src/headless.rs`
- Wire request shapes: `src/protocol/framing.rs`
- Server handling: `src/server/event_loop.rs`

Targeted TUI commands required new optional id fields in `ClientRequest`; `PROTOCOL_VERSION` was incremented with the version-1 API reset. `CONFIG_API_VERSION` is independent of `PROTOCOL_VERSION`.

## Granular events

`diff_session_state` in `src/client/event_loop.rs` emits `WorkspaceRenamed` and `WorkspaceDirectoryChanged` by comparing old/new workspace snapshots, alongside the existing `SessionRenamed`, `TabRenamed`, and `TabIndexChanged` events. Event scope masks in `src/lua/config.rs` allow Session/Workspace scoping for the Workspace field events.
