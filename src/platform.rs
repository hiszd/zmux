//! Operating-system queries used by zmux, behind one interface.
//!
//! Linux reads `/proc`. Windows (which has no POSIX process groups and no
//! ConPTY foreground-job concept) walks the shell's process tree with
//! Toolhelp and reads process details with Win32 APIs; its working-directory
//! query reads the target's PEB through `NtQueryInformationProcess`, the
//! only supported-ish route to a remote process's current directory. Other
//! platforms return `None` for every query until they get an implementation;
//! `docs/reference/platform-support.md` lists what each platform needs.

use std::{
  path::PathBuf,
  sync::OnceLock,
};

/// Queries that depend on the host operating system.
///
/// The identifier is a process ID: on Unix, the PTY foreground process
/// group leader's PID; on Windows, the shell child's PID (the Windows
/// implementation descends to the foreground descendant from there).
pub trait SystemInfo {
  /// Executable name of the process with the given identifier.
  fn process_name(pid: u32) -> Option<String>;

  /// Working directory of the process with the given identifier.
  fn process_directory(pid: u32) -> Option<PathBuf>;

  /// Host name of the machine running zmux.
  fn host_name() -> Option<String>;
}

/// The [`SystemInfo`] implementation for the platform being compiled.
#[cfg(target_os = "linux")]
pub type Current = linux::Linux;

/// The [`SystemInfo`] implementation for the platform being compiled.
#[cfg(target_os = "windows")]
pub type Current = windows::Windows;

/// The [`SystemInfo`] implementation for the platform being compiled.
#[cfg(not(any(target_os = "linux", target_os = "windows")))]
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
    fn process_name(pid: u32) -> Option<String> {
      let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
      let name = name.trim();
      (!name.is_empty()).then(|| name.to_owned())
    }

    fn process_directory(pid: u32) -> Option<PathBuf> {
      std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
    }

    fn host_name() -> Option<String> {
      let name = std::fs::read_to_string("/proc/sys/kernel/hostname").ok()?;
      let name = name.trim();
      (!name.is_empty()).then(|| name.to_owned())
    }
  }
}

#[cfg(target_os = "windows")]
mod windows {
  use std::path::PathBuf;

  use windows_sys::Win32::{
    Foundation::{
      CloseHandle,
      HANDLE,
      INVALID_HANDLE_VALUE,
    },
    System::{
      Diagnostics::{
        Debug::ReadProcessMemory,
        ToolHelp::{
          CreateToolhelp32Snapshot,
          PROCESSENTRY32W,
          Process32FirstW,
          Process32NextW,
          TH32CS_SNAPPROCESS,
        },
      },
      LibraryLoader::{
        GetProcAddress,
        LoadLibraryW,
      },
      SystemInformation::{
        ComputerNameNetBIOS,
        GetComputerNameExW,
      },
      Threading::{
        OpenProcess,
        PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_VM_READ,
        QueryFullProcessImageNameW,
      },
    },
  };

  use super::SystemInfo;

  /// Reads process and host information with Win32 APIs.
  pub struct Windows;

  impl SystemInfo for Windows {
    fn process_name(pid: u32) -> Option<String> {
      let target = foreground_descendant(pid);
      image_stem(target)
    }

    fn process_directory(pid: u32) -> Option<PathBuf> {
      let target = foreground_descendant(pid);
      process_current_directory(target)
    }

    fn host_name() -> Option<String> {
      // SAFETY: `buffer` points to writable, correctly sized storage; the
      // length is passed by pointer and updated by the callee. All other
      // arguments are fixed constants.
      unsafe {
        let mut length: u32 = 256;
        let mut buffer = vec![0_u16; length as usize];
        let ok = GetComputerNameExW(ComputerNameNetBIOS, buffer.as_mut_ptr(), &mut length);
        if ok == 0 {
          return None;
        }
        buffer.truncate(length as usize);
        let name = String::from_utf16_lossy(&buffer);
        let name = name.trim_end_matches('\0').trim();
        (!name.is_empty()).then(|| name.to_owned())
      }
    }
  }

  /// Returns `root` or its foreground descendant: the most recently started
  /// child in the tree rooted at `root`, or `root` itself when it has no
  /// living children. Windows has no foreground-process-group concept, so
  /// the newest descendant is the best available proxy for "the program the
  /// user is running in this Tab".
  fn foreground_descendant(root: u32) -> u32 {
    let children = process_children(root);
    children.into_iter().max().unwrap_or(root)
  }

  /// All direct children of `parent`, from a single process snapshot.
  fn process_children(parent: u32) -> Vec<u32> {
    // SAFETY: Every handle returned by the Toolhelp APIs is closed exactly
    // once; the entry struct is zero-initialized before each use.
    unsafe {
      let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
      if snapshot == INVALID_HANDLE_VALUE {
        return Vec::new();
      }
      let mut children = Vec::new();
      let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..std::mem::zeroed()
      };
      if Process32FirstW(snapshot, &mut entry) != 0 {
        loop {
          if entry.th32ParentProcessID == parent {
            children.push(entry.th32ProcessID);
          }
          if Process32NextW(snapshot, &mut entry) == 0 {
            break;
          }
        }
      }
      CloseHandle(snapshot);
      children
    }
  }

  /// File-stem of the image backing `pid`, e.g. `nvim` for `nvim.exe`.
  fn image_stem(pid: u32) -> Option<String> {
    // SAFETY: `process` is a valid handle for the duration of the call
    // (closed exactly once below); `buffer` is writable, sized storage.
    unsafe {
      let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
      if process.is_null() {
        return None;
      }
      let mut buffer = vec![0_u16; 1024];
      let mut length = buffer.len() as u32;
      let ok = QueryFullProcessImageNameW(process, 0, buffer.as_mut_ptr(), &mut length);
      CloseHandle(process);
      if ok == 0 {
        return None;
      }
      buffer.truncate(length as usize);
      let path = String::from_utf16_lossy(&buffer);
      let stem = PathBuf::from(path.trim_end_matches('\0'))
        .file_stem()?
        .to_string_lossy()
        .into_owned();
      (!stem.is_empty()).then_some(stem)
    }
  }

  /// Current directory of `pid`, read from its PEB.
  ///
  /// There is no supported Win32 API for a remote process's working
  /// directory, so this walks `NtQueryInformationProcess` →
  /// `PEB.ProcessParameters` → `RTL_USER_PROCESS_PARAMETERS.CurrentDirectoryPath`
  /// (64-bit offsets). Returns `None` on 32-bit or when any step fails —
  /// the callers already treat `None` as "unknown".
  fn process_current_directory(pid: u32) -> Option<PathBuf> {
    #[cfg(target_pointer_width = "64")]
    {
      // SAFETY: Each handle is closed exactly once; every read targets
      // memory inside the target process, bounds-checked by the OS.
      unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ, 0, pid);
        if process.is_null() {
          return None;
        }
        let directory = read_peb_current_directory(process);
        CloseHandle(process);
        directory
      }
    }
    #[cfg(not(target_pointer_width = "64"))]
    {
      let _ = pid;
      None
    }
  }

  #[cfg(target_pointer_width = "64")]
  #[repr(C)]
  struct ProcessBasicInformation {
    exit_status: i32,
    peb_base_address: *mut std::ffi::c_void,
    affinity_mask: usize,
    base_priority: i32,
    unique_process_id: usize,
    inherited_from_unique_process_id: usize,
  }

  type NtQueryInformationProcess =
    unsafe extern "system" fn(HANDLE, u32, *mut std::ffi::c_void, u32, *mut u32) -> i32;

  #[cfg(target_pointer_width = "64")]
  unsafe fn read_peb_current_directory(process: HANDLE) -> Option<PathBuf> {
    const PROCESS_BASIC_INFORMATION_CLASS: u32 = 0;
    const PEB_PROCESS_PARAMETERS_OFFSET: usize = 0x20;
    const PARAMETERS_CURRENT_DIRECTORY_OFFSET: usize = 0x38;

    let ntdll_name: Vec<u16> = "ntdll.dll\0".encode_utf16().collect();
    // SAFETY: `ntdll_name` is a valid NUL-terminated wide string for the call.
    let module = unsafe { LoadLibraryW(ntdll_name.as_ptr()) };
    if module.is_null() {
      return None;
    }
    let name: Vec<u8> = b"NtQueryInformationProcess\0".to_vec();
    // SAFETY: `name` is a valid NUL-terminated C string; `function` is the
    // NtQueryInformationProcess export, matching the function-pointer type.
    let function = unsafe { GetProcAddress(module, name.as_ptr()) }?;
    let query: NtQueryInformationProcess =
      unsafe { std::mem::transmute::<_, NtQueryInformationProcess>(function) };

    let mut basic = ProcessBasicInformation {
      exit_status: 0,
      peb_base_address: std::ptr::null_mut(),
      affinity_mask: 0,
      base_priority: 0,
      unique_process_id: 0,
      inherited_from_unique_process_id: 0,
    };
    // SAFETY: `basic` is correctly sized, typed storage for the query result.
    let status = unsafe {
      query(
        process,
        PROCESS_BASIC_INFORMATION_CLASS,
        &mut basic as *mut _ as *mut std::ffi::c_void,
        std::mem::size_of::<ProcessBasicInformation>() as u32,
        std::ptr::null_mut(),
      )
    };
    if status != 0 || basic.peb_base_address.is_null() {
      return None;
    }

    let mut parameters: *mut std::ffi::c_void = std::ptr::null_mut();
    let mut read = 0_usize;
    let ok = unsafe {
      ReadProcessMemory(
        process,
        (basic.peb_base_address as usize + PEB_PROCESS_PARAMETERS_OFFSET) as *const _,
        &mut parameters as *mut _ as *mut _,
        std::mem::size_of::<*mut std::ffi::c_void>(),
        &mut read,
      )
    };
    if ok == 0 || parameters.is_null() {
      return None;
    }

    // UNICODE_STRING at CurrentDirectoryPath: Length (u16) then Buffer.
    let mut length = 0_u16;
    let ok = unsafe {
      ReadProcessMemory(
        process,
        (parameters as usize + PARAMETERS_CURRENT_DIRECTORY_OFFSET) as *const _,
        &mut length as *mut _ as *mut _,
        std::mem::size_of::<u16>(),
        &mut read,
      )
    };
    if ok == 0 || length == 0 {
      return None;
    }
    let mut buffer_ptr: *mut u16 = std::ptr::null_mut();
    let ok = unsafe {
      ReadProcessMemory(
        process,
        (parameters as usize + PARAMETERS_CURRENT_DIRECTORY_OFFSET + 8) as *const _,
        &mut buffer_ptr as *mut _ as *mut _,
        std::mem::size_of::<*mut u16>(),
        &mut read,
      )
    };
    if ok == 0 || buffer_ptr.is_null() {
      return None;
    }
    let mut buffer = vec![0_u16; (length / 2) as usize];
    let ok = unsafe {
      ReadProcessMemory(
        process,
        buffer_ptr as *const _,
        buffer.as_mut_ptr() as *mut _,
        length as usize,
        &mut read,
      )
    };
    if ok == 0 {
      return None;
    }
    let directory = String::from_utf16_lossy(&buffer);
    let directory = directory.trim_end_matches('\0').trim();
    (!directory.is_empty()).then(|| PathBuf::from(directory))
  }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
  use super::*;

  #[test]
  fn linux_reports_this_process_directory_and_host_name() {
    let directory = std::env::current_dir().expect("current directory");
    let process_id = std::process::id();
    assert_eq!(Current::process_directory(process_id), Some(directory));
    assert!(Current::process_name(process_id).is_some());
    assert!(host_name().is_some());
  }
}

#[cfg(all(test, target_os = "windows"))]
mod windows_tests {
  use super::*;

  #[test]
  fn windows_reports_this_process_directory_name_and_host_name() {
    let directory = std::env::current_dir().expect("current directory");
    let process_id = std::process::id();
    assert_eq!(Current::process_directory(process_id), Some(directory));
    assert!(Current::process_name(process_id).is_some());
    assert!(host_name().is_some());
  }
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
mod unsupported {
  use std::path::PathBuf;

  use super::SystemInfo;

  /// Placeholder for platforms without an implementation yet.
  pub struct Unsupported;

  impl SystemInfo for Unsupported {
    fn process_name(_pid: u32) -> Option<String> { None }

    fn process_directory(_pid: u32) -> Option<PathBuf> { None }

    fn host_name() -> Option<String> { None }
  }
}
