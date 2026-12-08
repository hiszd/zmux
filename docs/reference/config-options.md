# Configuration options

Options are set on `opt` in `zmux/zmux.lua`. `opt.config_version = 1` must be the first executable statement. See the [configuration guide](../guides/configuration.md) for file locations and loading rules.

| Option | Type | Effective default | Purpose |
|---|---|---|---|
| `config_version` | integer | required (`1`) | Selects the Lua configuration API version. |
| `cursor_shape` | `"block"`, `"underline"`, `"bar"` | `"block"` | Cursor shape while the PTY is focused. |
| `set_clipboard` | `"on"`, `"external"`, `"off"` | `"on"` | Where clipboard writes (OSC 52 from PTY applications and mouse-selection copies) are delivered. `"on"` writes both the local system clipboard and OSC 52 to the outer terminal, so clipboard forwarding works over SSH; `"external"` writes only OSC 52 to the outer terminal; `"off"` writes only the local system clipboard. When forwarding is on, PTY applications are told via DA1 parameter 52, XTGETTCAP (`Ms`), and XTVERSION, and `TERM_PROGRAM=zmux` is set in the PTY environment. |
| `get_clipboard` | `"both"`, `"request"`, `"buffer"`, `"off"` | `"both"` | How application clipboard-read requests (OSC 52 queries) are answered. `"both"` queries the outer terminal first and falls back to the last text copied through zmux on timeout; `"request"` only queries the outer terminal (which may prompt); `"buffer"` only answers from the last copied text; `"off"` ignores read requests. |
| `live_reload` | boolean | `false` | Watch the active config file and reload the Client config after edits. |
| `default_shell` | string | `/usr/bin/fish` in the built-in config (Unix only) | Shell for newly created Sessions. With no explicit setting, zmux uses `$SHELL` on Unix (`/bin/sh` fallback); on Windows it prefers `pwsh`, then `powershell`, then `cmd.exe`. |
| `prefix_key` | string | `"<C-Space>"` | Single key that starts a global binding sequence. |
| `sequence_timeout_ms` | integer | `700` | Milliseconds to wait for the next sequence key; `0` disables automatic timeouts. |
| `notify.durations.info` | integer | `3000` | Milliseconds an info notification stays visible. |
| `notify.durations.success` | integer | info duration | Success notification duration. |
| `notify.durations.warn` | integer | info duration | Warning notification duration. |
| `notify.durations.err` | integer | info duration | Error notification duration. |
| `ui.pty.border` | border preset | `"plain"` | Ratatui border around the PTY; `"none"` gives terminal cells the full panel area. |
| `ui.pty.border_style` | style table or `cmd.style.ref(...)` | `cmd.style.ref("Pty.Border")` | PTY border style. |
| `ui.which.maxcolumns` | integer | `7` | Maximum which-key columns. |
| `ui.which.maxheight` | integer or percentage string | code fallback `"55%"`; built-in config sets `"60%"` | Which-key height, clamped to 60% of the terminal height. |

Typed declarations for all options live in [`lua/zmux.lua`](../../lua/zmux.lua).

## Environment variables

| Variable | Purpose |
|---|---|
| `ZMUX_CONFIG` | Select an explicit config file instead of the platform default. |
| `ZMUX_LOG` | Override the normal log file path. |
| `ZMUX_TRACE` | When set, enable the detailed trace log. |
| `ZMUX_TRACE_LOG` | Override the trace log path; defaults to `zmux-trace.log` beside the normal log. |
| `ZMUX_SESSION` | Set by the Server in every Tab's PTY: the Tab's Session id. Read-only; agents use it for context. |
| `ZMUX_WORKSPACE` | Set by the Server in every Tab's PTY: the Tab's Workspace id. |
| `ZMUX_TAB` | Set by the Server in every Tab's PTY: the Tab's own id. |
| `ZMUX_BIN_DIR` | Set by the Server in every Tab's PTY: directory holding the server's `zmux` executable (also prepended to `PATH` inside Tabs). |
| `ZMUX_OSC52` | Set by the Client in the PTY environment when clipboard forwarding is on. |
| `ZMUX_INSIDE_CLIENT` | Set by the Server in every Tab's PTY to `1`; nested zmux clients are refused. |

Default normal log locations:

- `$XDG_STATE_HOME/zmux/zmux.log` (or `~/.local/state/zmux/zmux.log`) on Linux and other Unix-like systems.
- `~/Library/Logs/zmux/zmux.log` on macOS.
- `%LOCALAPPDATA%/zmux/logs/zmux.log` on Windows.
