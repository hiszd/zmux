# Named Sessions

Status: Accepted. Supersedes the Session-numbering decision in [ADR 0001](0001-server-owned-session-lifecycle.md).

Context: ADR 0001 adopted monotonic Session Numbers as the user-facing identity. That model was replaced during implementation: Sessions now have user-facing names, while stable numeric ids remain the identifier used by Lua, IPC, and headless callers.

Decision: A Session is identified to users by a unique name. `zmux new NAME` attaches to an existing named Session or creates it when missing; `zmux new NAME --strict` fails when it already exists. Launching without a target creates a Session named after the launch directory basename, with a numeric suffix when that name is already in use. Renaming a Session does not change its stable numeric id, and numeric suffixes remain part of the string name.

Consequences: User-facing documentation and commands use Session names. Lua and headless callers use stable decimal-string ids for targeting; only `cmd.session.focus` also accepts a name. Earlier docs that refer to Session Numbers, `zmux --session N`, or monotonic numbering are historical and must not be read as the current contract.
