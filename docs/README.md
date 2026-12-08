# zmux documentation

Start with the [README](../README.md) for installation, a quick start, and the main entry points.

## Guides

Task-oriented documents for users:

- [Sessions and Workspaces](guides/sessions.md) — lifecycle, shared state, and PTY sizing.
- [Lua configuration](guides/configuration.md) — config location, versioning, events, keys, reload, and logging.
- [UI Elements](guides/ui-elements.md) — Bars, Layouts, styles, focus, keys, and dialogs.
- [Headless scripting](guides/headless-scripting.md) — `zmux run`, command grammar, and output channels.
- [Agents](guides/agents.md) — the agent skill, driving Tabs from the CLI/Lua, and program status.

## Reference

Authoritative contracts and lookup tables:

- [Lua API](lua-api.md) — version-1 command grammar, contexts, results, and events.
- [CLI reference](reference/cli.md) — commands, options, warnings, and errors.
- [Configuration options](reference/config-options.md) — `opt.*` values and environment variables.
- [Events](reference/events.md) — event names, fields, scopes, and ordering.
- [Terminology](reference/terminology.md) — canonical domain language.
- [Platform support](reference/platform-support.md) — process and host queries by platform.
- [LuaLS definitions](../lua/zmux.lua) — typed Lua API declarations.

## Explanation and architecture

Why the design works the way it does:

- [Server/client contract](architecture/server-client-contract.md) — ownership, IPC, and lifecycle.
- [Lua command contexts](architecture/lua-command-contexts.md) — maintainer implementation map.
- [Keybind system](architecture/keybind-system.md) — sequences, notation, and dispatch.
- [Remote access](explanation/remote-access.md) — why it is deferred.
- [Architecture decision records](adr/) — accepted design decisions.

## Contributing

- [Contribution guide](contributing/contribution-guide.md) — where to change code and tests.
- [Root contributing pointer](../CONTRIBUTING.md).

## Historical documents

These records explain earlier decisions and plans. They are not current contracts:

- [ADR 0001](adr/0001-server-owned-session-lifecycle.md) — superseded by named Sessions; see [ADR 0004](adr/0004-named-sessions.md).
- [Server/Client migration plan](history/implementation-plan.md).
- [Headless Lua scripting handoff](history/headless-scripting-api-handoff.md).
- [Alacritty terminal migration plan](history/alacritty-terminal-migration.md).
- [tmux daemon and socket notes](history/research/tmux-daemon-and-socket.md).
- [tmux session management notes](history/research/tmux-session-management.md).
