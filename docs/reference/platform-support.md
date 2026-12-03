# Platform Support for Process and Host Queries

This document covers process and host queries only; it is not an overall platform support matrix. Return to the [documentation index](../README.md).

zmux reads three pieces of operating-system state through the `SystemInfo` trait in `src/platform.rs`:

| Query | Used for | Linux (implemented) |
|---|---|---|
| `process_name(pid)` | Tab `process`, `TerminalInfoChanged` | `/proc/<pid>/comm` |
| `process_directory(pid)` | Tab `directory`, `TerminalInfoChanged` | `readlink /proc/<pid>/cwd` |
| `host_name()` | Global `machine` | `/proc/sys/kernel/hostname` |

On Unix, `<pid>` is the PTY's foreground process group leader, from `MasterPty::process_group_leader()` in `portable-pty`. On Windows there is no foreground process group, so `<pid>` is the shell child's PID (`Child::process_id()`) and the Windows implementation descends to the shell's most recently started child process as the foreground proxy. `Pane::foreground_process_name` and `Pane::foreground_directory` in `src/pane/process.rs` call the trait; no other code should call OS APIs for these values.

Every query returns `None` when unavailable. Lua then sees `nil`, and the code that builds Lua values must keep working.

## Current status

| Platform | Status |
|---|---|
| Linux | Implemented through `/proc`. |
| macOS | Not implemented. Every query returns `None`. |
| Windows | Implemented through Win32 APIs (`CreateToolhelp32Snapshot`, `QueryFullProcessImageNameW`, PEB read via `NtQueryInformationProcess`, `GetComputerNameExW`). |
| Other Unix (BSD) | Not implemented. Every query returns `None`. |

The process and directory features are not complete on a platform until its implementation is in place.

## What each platform needs

### macOS

- **Foreground process group:** confirm that `portable-pty`'s `process_group_leader()` returns the foreground group on macOS. If it does not, find another way to identify the PTY's foreground job.
- **Process name:** the executable name of the process group leader, for example `proc_pidpath` from `libproc` or `sysctl` with `KERN_PROC_PID`.
- **Working directory:** `proc_pidinfo` with `PROC_PIDVNODEPATHINFO` for the process's current directory.
- **Host name:** `gethostname`, or `sysctl kern.hostname`.
- **Tests:** a test that the directory matches `std::env::current_dir()` for the test process, gated on the platform, as in `src/platform.rs`.

### Windows (implemented)

- **Foreground process:** Windows has no POSIX process groups and ConPTY exposes no foreground job, so the design decision was: the shell child is the root, and the most recently started direct child of the shell stands in for "the Tab's program" (falling back to the shell itself when it has no children). `Pane::foreground_pid` supplies the shell PID; `windows::foreground_descendant` refines it.
- **Process name:** the image stem from `QueryFullProcessImageNameW` (e.g. `nvim` for `nvim.exe`).
- **Working directory:** `NtQueryInformationProcess` (`ProcessBasicInformation`) gives the PEB address; the current directory is read from `PEB.ProcessParameters.CurrentDirectoryPath` with `ReadProcessMemory` (64-bit offsets; 32-bit returns `None`). There is no supported Win32 API for this.
- **Host name:** `GetComputerNameExW(ComputerNameNetBIOS)`.
- **Path formatting:** directories are native Windows paths; Lua receives them via `to_string_lossy`, so non-UTF-8 paths can be lossy (shared limitation with other platforms).
- **Child cleanup:** shell children are assigned to a Job Object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, so dropping a Tab reaps its whole process tree.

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
