# tmux Daemon and Socket Lifecycle: Primary-Source Notes

> Historical research notes. The tmux findings remain useful; the zmux decisions that followed them were later revised. The current contract is [terminology](../../reference/terminology.md) and [ADR 0004](../../adr/0004-named-sessions.md).

Research date: 2026-10-12

## Summary

tmux separates the **server** that owns sessions and PTYs from the **client** that owns the user's attached terminal. The client connects to a local Unix-domain stream socket. On first use, a client command that needs a server starts one; later invocations connect to the same server. Detaching ends the client attachment but leaves the server and sessions running. The default server exits when no sessions remain, not merely because a client detached.

## Findings

### Client/server process model

- The tmux server manages clients, sessions, windows, and panes. The server and each client are separate processes communicating over a socket.
- A client connects first. If the socket is absent or refuses a connection and the command allows startup, clients coordinate through a lock file before starting a server, avoiding a concurrent-start race.
- Normal startup forks and daemonizes. tmux also uses a private socket pair to connect the initiating client to the newly started server; the server listens on its named socket for subsequent clients.
- `-D` starts without daemonizing and disables `exit-empty`; `-N` suppresses automatic server startup. With no command, tmux runs its configured default client command, normally `new-session`.

Sources: [tmux manual — DESCRIPTION and SYNOPSIS](https://man.openbsd.org/tmux.1), [client connection/start lock](https://github.com/tmux/tmux/blob/master/client.c), [server startup and listener](https://github.com/tmux/tmux/blob/master/server.c), [fork/daemon helper](https://github.com/tmux/tmux/blob/master/proc.c), [command entry point and socket path](https://github.com/tmux/tmux/blob/master/tmux.c).

### Socket addressing and isolation

- By default, the socket is under `TMUX_TMPDIR`, or `/tmp` when unset, in a per-UID `tmux-UID` directory, with socket name `default`.
- `-L name` chooses another socket name in that directory. `-S path` specifies a full socket path and takes precedence over `-L`. Different sockets identify independent servers and session sets.
- tmux validates the socket directory and uses private permissions. The XDG Base Directory Specification explicitly designates `$XDG_RUNTIME_DIR` for user-specific runtime objects such as sockets: it must be user-owned, mode `0700`, local, and tied to the login lifetime. If it is unset, applications should use a secure replacement and warn.
- `TMUX` is used by nested tmux invocations to find the current server socket.

Sources: [tmux manual — `-L` and `-S`](https://man.openbsd.org/tmux.1), [socket path construction and directory checks](https://github.com/tmux/tmux/blob/master/tmux.c), [Unix socket creation and permissions](https://github.com/tmux/tmux/blob/master/server.c), [XDG Base Directory Specification — `$XDG_RUNTIME_DIR`](https://specifications.freedesktop.org/basedir-spec/latest/#variables).

### Detach, reattach, and server lifetime

- Detach is a client operation: `detach-client` ends an attachment without destroying its target session.
- `attach-session` attaches to an existing session; `new-session -A` attaches when a requested name exists and otherwise creates it.
- `kill-session` destroys one session and detaches its clients. `kill-server` destroys all server clients and sessions.
- By default, the server stays alive while sessions exist, even with no attached clients. `exit-empty` defaults on, so the server exits once no sessions remain. `exit-unattached` is a separate option for exiting when there are no attached clients.
- This is persistence across detach/disconnect while the server remains alive, not durable recovery across server termination or reboot.

Sources: [tmux manual — CLIENTS AND SESSIONS and session commands](https://man.openbsd.org/tmux.1), [server exit conditions](https://github.com/tmux/tmux/blob/master/server.c), [detach implementation](https://github.com/tmux/tmux/blob/master/cmd-detach-client.c), [client detach handling](https://github.com/tmux/tmux/blob/master/server-client.c), [session destruction](https://github.com/tmux/tmux/blob/master/cmd-kill-session.c), [option defaults](https://github.com/tmux/tmux/blob/master/options-table.c).

## zmux mapping (current)

The process model studied here informed zmux's background Server, local IPC transport, detach semantics, and server lifetime. zmux later replaced the numbered-Session decisions originally recorded in this note: Sessions are now named, `zmux new NAME` provides attach-or-create semantics, and there is no built-in Workspace Drawer. See [Sessions and Workspaces](../../guides/sessions.md) for the current model.

The original decisions also called for `$XDG_RUNTIME_DIR` with a private fallback and per-Session maximum PTY geometry; those parts remain in the current design.
