# Platform Support for Process and Host Queries

This document covers process and host queries only; it is not an overall platform support matrix. Return to the [documentation index](../README.md).

zmux reads three pieces of operating-system state through the `SystemInfo` trait in `src/platform.rs`:

| Query | Used for | Linux (implemented) |
|---|---|---|
| `process_name(pgid)` | Tab `process`, `TerminalInfoChanged` | `/proc/<pgid>/comm` |
| `process_directory(pgid)` | Tab `directory`, `TerminalInfoChanged` | `readlink /proc/<pgid>/cwd` |
| `host_name()` | Global `machine` | `/proc/sys/kernel/hostname` |

`<pgid>` is the PTY's foreground process group, from `MasterPty::process_group_leader()` in `portable-pty`. `Pane::foreground_process_name` and `Pane::foreground_directory` in `src/pane/process.rs` call the trait; no other code should call OS APIs for these values.

Every query returns `None` when unavailable. Lua then sees `nil`, and the code that builds Lua values must keep working.

## Current status

| Platform | Status |
|---|---|
| Linux | Implemented through `/proc`. |
| macOS | Not implemented. Every query returns `None`. |
| Windows | Not implemented. Every query returns `None`. |
| Other Unix (BSD) | Not implemented. Every query returns `None`. |

The process and directory features are not complete on a platform until its implementation is in place.

## What each platform needs

### macOS

- **Foreground process group:** confirm that `portable-pty`'s `process_group_leader()` returns the foreground group on macOS. If it does not, find another way to identify the PTY's foreground job.
- **Process name:** the executable name of the process group leader, for example `proc_pidpath` from `libproc` or `sysctl` with `KERN_PROC_PID`.
- **Working directory:** `proc_pidinfo` with `PROC_PIDVNODEPATHINFO` for the process's current directory.
- **Host name:** `gethostname`, or `sysctl kern.hostname`.
- **Tests:** a test that the directory matches `std::env::current_dir()` for the test process, gated on the platform, as in `src/platform.rs`.

### Windows

- **Foreground process group:** Windows has no POSIX process groups, and ConPTY does not expose a foreground job the way a Unix PTY does. Decide which process is "the Tab's program" first; this is the main open design question. Options include the shell's direct child, or the most recently created child of the shell.
- **Process name:** the image name, for example `QueryFullProcessImageNameW`.
- **Working directory:** read the target process's current directory. This needs `NtQueryInformationProcess` and a read of the remote PEB, or an equivalent supported API.
- **Host name:** `GetComputerNameExW`.
- **Path formatting:** check that directories are returned as native Windows paths and that Lua receives them consistently with other platforms.

### Other Unix (BSD)

- **Process name and directory:** `kinfo_proc` through `sysctl` for the name; `kern.proc.cwd` or `procstat` for the directory. Confirm each on the target release.
- **Host name:** `gethostname`.

## Checklist before a platform counts as supported

1. Implement `SystemInfo` for the platform and make it the `Current` type in `src/platform.rs` under the right `cfg`.
2. Confirm `foreground_process_name` and `foreground_directory` return the expected values for a shell and for a running child program.
3. Confirm `host_name` matches the host's configured name.
4. Add a platform-gated test in `src/platform.rs`, like the Linux one.
5. Confirm that `TerminalInfoChanged` fires on a directory change and on a process change, and that polling cost is acceptable for the platform's process-listing API.
6. Update the status table in this document.
