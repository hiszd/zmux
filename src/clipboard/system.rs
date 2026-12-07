use std::io;
#[cfg(not(windows))]
use std::process::{
  Command,
  Stdio,
};

pub trait ClipboardProvider {
  fn read(&self) -> io::Result<String>;
  fn write(&self, text: &str) -> io::Result<()>;
}

#[derive(Clone, Copy, Default)]
pub struct SystemClipboard;

impl ClipboardProvider for SystemClipboard {
  fn read(&self) -> io::Result<String> {
    #[cfg(windows)]
    {
      return windows::read();
    }
    #[cfg(not(windows))]
    {
      #[cfg(all(unix, not(target_os = "macos")))]
      let output = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        Command::new("wl-paste").output()?
      } else {
        Command::new("xclip")
          .args(["-selection", "clipboard", "-o"])
          .output()?
      };
      #[cfg(target_os = "macos")]
      let output = Command::new("pbpaste").output()?;
      if output.status.success() {
        String::from_utf8(output.stdout)
          .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
      } else {
        Err(io::Error::other("clipboard read command failed"))
      }
    }
  }

  fn write(&self, text: &str) -> io::Result<()> {
    #[cfg(windows)]
    {
      return windows::write(text);
    }
    #[cfg(not(windows))]
    {
      #[cfg(all(unix, not(target_os = "macos")))]
      let mut command = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        Command::new("wl-copy")
      } else {
        let mut command = Command::new("xclip");
        command.args(["-selection", "clipboard"]);
        command
      };
      #[cfg(target_os = "macos")]
      let mut command = Command::new("pbcopy");

      let mut child = command.stdin(Stdio::piped()).spawn()?;
      let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("clipboard stdin unavailable"))?;
      stdin.write_all(text.as_bytes())?;
      let status = child.wait()?;
      if status.success() {
        Ok(())
      } else {
        Err(io::Error::other("clipboard command failed"))
      }
    }
  }
}

#[cfg(not(windows))]
use std::io::Write;

#[cfg(windows)]
mod windows {
  use std::io;

  use windows_sys::Win32::{
    Foundation::{
      GlobalFree,
      HANDLE,
    },
    System::{
      DataExchange::{
        CloseClipboard,
        EmptyClipboard,
        GetClipboardData,
        OpenClipboard,
        SetClipboardData,
      },
      Memory::{
        GMEM_MOVEABLE,
        GlobalAlloc,
        GlobalLock,
        GlobalSize,
        GlobalUnlock,
      },
    },
    UI::WindowsAndMessaging::GetForegroundWindow,
  };

  const CF_UNICODETEXT: u32 = 13;

  /// Reads `CF_UNICODETEXT` from the clipboard.
  pub fn read() -> io::Result<String> {
    // SAFETY: The clipboard is opened and closed exactly once; every
    // handle obtained from it is only read while the clipboard is open.
    unsafe {
      if OpenClipboard(GetForegroundWindow()) == 0 {
        return Err(io::Error::other("could not open clipboard"));
      }
      let handle = GetClipboardData(CF_UNICODETEXT);
      if handle.is_null() {
        CloseClipboard();
        return Err(io::Error::other("clipboard has no text content"));
      }
      let locked = GlobalLock(handle as *mut _);
      if locked.is_null() {
        CloseClipboard();
        return Err(io::Error::other("could not lock clipboard data"));
      }
      let size = GlobalSize(handle as *mut _);
      let bytes = std::slice::from_raw_parts(locked as *const u8, size);
      let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|chunk| u16::from_ne_bytes([chunk[0], chunk[1]]))
        .collect();
      GlobalUnlock(handle as *mut _);
      CloseClipboard();
      let text = String::from_utf16_lossy(&units);
      Ok(text.trim_end_matches('\0').to_owned())
    }
  }

  /// Writes `text` to the clipboard as `CF_UNICODETEXT`.
  pub fn write(text: &str) -> io::Result<()> {
    let units: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let size = units.len() * std::mem::size_of::<u16>();
    // SAFETY: The global handle is owned by the clipboard after a
    // successful SetClipboardData (never freed by us); on failure it is
    // freed exactly once. The clipboard is opened/closed exactly once.
    unsafe {
      if OpenClipboard(GetForegroundWindow()) == 0 {
        return Err(io::Error::other("could not open clipboard"));
      }
      if EmptyClipboard() == 0 {
        CloseClipboard();
        return Err(io::Error::other("could not empty clipboard"));
      }
      let handle = GlobalAlloc(GMEM_MOVEABLE, size);
      if handle.is_null() {
        CloseClipboard();
        return Err(io::Error::other("could not allocate clipboard data"));
      }
      let locked = GlobalLock(handle);
      if locked.is_null() {
        GlobalFree(handle);
        CloseClipboard();
        return Err(io::Error::other("could not lock clipboard data"));
      }
      std::ptr::copy_nonoverlapping(units.as_ptr(), locked as *mut u16, units.len());
      GlobalUnlock(handle);
      if SetClipboardData(CF_UNICODETEXT, handle as HANDLE).is_null() {
        GlobalFree(handle);
        CloseClipboard();
        return Err(io::Error::other("could not set clipboard data"));
      }
      CloseClipboard();
      Ok(())
    }
  }
}
