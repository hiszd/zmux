//! Operating-system queries used by zmux, behind one interface.
//!
//! Only Linux is implemented. Other platforms return `None` for every query
//! until they get an implementation; `docs/platform-support.md` lists what each
//! platform needs before process-aware features count as complete.

use std::{
  path::PathBuf,
  sync::OnceLock,
};

/// Queries that depend on the host operating system.
pub trait SystemInfo {
  /// Executable name of the process group leader with the given identifier.
  fn process_name(process_group: i32) -> Option<String>;

  /// Working directory of the process group leader with the given identifier.
  fn process_directory(process_group: i32) -> Option<PathBuf>;

  /// Host name of the machine running zmux.
  fn host_name() -> Option<String>;
}

/// The [`SystemInfo`] implementation for the platform being compiled.
#[cfg(target_os = "linux")]
pub type Current = linux::Linux;

/// The [`SystemInfo`] implementation for the platform being compiled.
#[cfg(not(target_os = "linux"))]
pub type Current = unsupported::Unsupported;

/// Returns the host name, read once per process.
pub fn host_name() -> Option<&'static str> {
  static HOST_NAME: OnceLock<Option<String>> = OnceLock::new();
  HOST_NAME.get_or_init(Current::host_name).as_deref()
}

#[cfg(target_os = "linux")]
mod linux {
  use std::path::PathBuf;

  use super::SystemInfo;

  /// Reads process and host information from `/proc`.
  pub struct Linux;

  impl SystemInfo for Linux {
    fn process_name(process_group: i32) -> Option<String> {
      let name = std::fs::read_to_string(format!("/proc/{process_group}/comm")).ok()?;
      let name = name.trim();
      (!name.is_empty()).then(|| name.to_owned())
    }

    fn process_directory(process_group: i32) -> Option<PathBuf> {
      std::fs::read_link(format!("/proc/{process_group}/cwd")).ok()
    }

    fn host_name() -> Option<String> {
      let name = std::fs::read_to_string("/proc/sys/kernel/hostname").ok()?;
      let name = name.trim();
      (!name.is_empty()).then(|| name.to_owned())
    }
  }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
  use super::*;

  #[test]
  fn linux_reports_this_process_directory_and_host_name() {
    let directory = std::env::current_dir().expect("current directory");
    let process_id = i32::try_from(std::process::id()).expect("process id fits i32");
    assert_eq!(Current::process_directory(process_id), Some(directory));
    assert!(Current::process_name(process_id).is_some());
    assert!(host_name().is_some());
  }
}

#[cfg(not(target_os = "linux"))]
mod unsupported {
  use std::path::PathBuf;

  use super::SystemInfo;

  /// Placeholder for platforms without an implementation yet.
  pub struct Unsupported;

  impl SystemInfo for Unsupported {
    fn process_name(_process_group: i32) -> Option<String> { None }

    fn process_directory(_process_group: i32) -> Option<PathBuf> { None }

    fn host_name() -> Option<String> { None }
  }
}
