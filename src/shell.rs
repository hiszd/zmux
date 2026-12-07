//! Shell resolution and per-shell invocation arguments.
//!
//! Every code path that needs a shell (TUI client, headless client, server
//! session preparation) resolves it through [`fallback_shell`] so the
//! platform rules live in one place.

use std::path::PathBuf;

/// Shell used when neither the configuration nor the platform environment
/// names one.
///
/// On Windows, prefer `pwsh` over `powershell` over `cmd.exe`: PowerShell's
/// console frees zmux from `cmd.exe`'s legacy codepage, which mangles
/// Unicode under ConPTY. On Unix, `$SHELL` wins with `/bin/sh` as fallback.
pub fn fallback_shell() -> PathBuf {
  #[cfg(windows)]
  {
    for candidate in ["pwsh", "powershell", "cmd"] {
      if let Some(found) = find_on_path(candidate) {
        return found;
      }
    }
    std::env::var_os("COMSPEC")
      .map(PathBuf::from)
      .unwrap_or_else(|| PathBuf::from("cmd.exe"))
  }
  #[cfg(not(windows))]
  {
    std::env::var_os("SHELL")
      .map(PathBuf::from)
      .unwrap_or_else(|| PathBuf::from("/bin/sh"))
  }
}

/// Arguments each shell kind needs to behave like an interactive login shell.
///
/// Unix shells get the historical `-il`. PowerShell gets `-NoLogo` (the
/// interactive banner otherwise prints on every new Tab). `cmd.exe` and
/// unknown shells get nothing.
pub fn shell_arguments(shell: &std::path::Path) -> &'static [&'static str] {
  let stem = shell
    .file_stem()
    .and_then(|stem| stem.to_str())
    .unwrap_or_default()
    .to_ascii_lowercase();
  match stem.as_str() {
    "fish" | "bash" | "zsh" | "sh" => &["-il"],
    "pwsh" | "powershell" => &["-NoLogo"],
    _ => &[],
  }
}

/// Serializes tests that spawn a real shell through a PTY.
///
/// Spawning shells (especially through ConPTY on Windows) is slow and
/// contended when several run at once: in parallel these tests took
/// over a minute each, while serially the whole group takes seconds.
/// Tests hold this guard for their whole duration so only one
/// shell-spawning test runs at a time within a test binary.
#[cfg(test)]
pub(crate) fn test_spawn_lock() -> std::sync::MutexGuard<'static, ()> {
  use std::sync::{
    Mutex,
    OnceLock,
  };

  static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
  LOCK
    .get_or_init(|| Mutex::new(()))
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Whether `name` resolves to an executable on `PATH`.
///
/// On Windows, also try the `.exe` suffix, since `PATH` entries there
/// conventionally name executables with it.
#[cfg(windows)]
fn find_on_path(name: &str) -> Option<PathBuf> {
  let path = std::env::var_os("PATH")?;
  let candidates = [name.to_owned(), format!("{name}.exe")];
  for directory in std::env::split_paths(&path) {
    for candidate in &candidates {
      let full = directory.join(candidate);
      if full.is_file() {
        return Some(full);
      }
    }
  }
  None
}

#[cfg(test)]
mod tests {
  use std::path::Path;

  use super::shell_arguments;

  #[test]
  fn unix_shells_get_login_and_interactive_flags() {
    assert_eq!(shell_arguments(Path::new("/usr/bin/fish")), &["-il"]);
    assert_eq!(shell_arguments(Path::new("/bin/bash")), &["-il"]);
    assert_eq!(shell_arguments(Path::new("/bin/zsh")), &["-il"]);
  }

  #[test]
  fn powershell_gets_no_logo_flag() {
    assert_eq!(
      shell_arguments(Path::new("C:/Windows/System32/WindowsPowerShell/v1.0/powershell.exe")),
      &["-NoLogo"]
    );
    assert_eq!(shell_arguments(Path::new("pwsh.exe")), &["-NoLogo"]);
  }

  #[test]
  fn cmd_and_unknown_shells_get_no_arguments() {
    assert_eq!(shell_arguments(Path::new("C:/Windows/System32/cmd.exe")), &[] as &[&str]);
    assert_eq!(shell_arguments(Path::new("/usr/bin/nu")), &[] as &[&str]);
  }
}
