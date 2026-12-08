//! Input splice for OSC 52 clipboard-read replies (Unix only).
//!
//! Crossterm reads terminal input from stdin (or `/dev/tty`) itself and has
//! no OSC 52 response event, so replies from the outer terminal cannot be
//! observed through it. This module splices the real stdin through a pty
//! pair: stdin (fd 0) becomes the pty slave, which crossterm keeps using
//! exactly as before, while a tee thread copies the real stdin bytes to the
//! pty master and scans them for OSC 52 replies.

use std::sync::mpsc::Sender;

use crate::clipboard::Osc52Scanner;

/// An OSC 52 clipboard-read reply: `(selection, decoded text)`.
pub type Osc52Reply = (char, String);

/// Non-Unix stub: there is no splice, so there is nothing to restore.
#[cfg(not(unix))]
pub struct Osc52Splice;

/// Restores the real tty's original termios when the Client exits.
///
/// Installing the splice replaces stdin (fd 0) with the pty slave, so
/// crossterm's `enable_raw_mode` — which targets fd 0 when it is a tty —
/// puts the *slave* into raw mode and never touches the real terminal.
/// The real tty would stay in canonical mode: keystrokes line-buffer and
/// echo locally, leader keys never dispatch, and typed text appears to
/// change color as the shell redraws it. To keep the byte stream flowing
/// per keystroke, the splice puts the real tty into raw mode itself and
/// restores the original settings on drop.
#[cfg(unix)]
pub struct Osc52Splice {
  saved_fd: std::os::unix::io::RawFd,
  original: Option<libc::termios>,
}

#[cfg(unix)]
impl Drop for Osc52Splice {
  fn drop(&mut self) {
    if let Some(original) = &self.original {
      unsafe {
        libc::tcsetattr(self.saved_fd, libc::TCSANOW, original);
        libc::close(self.saved_fd);
      }
    } else {
      unsafe {
        libc::close(self.saved_fd);
      }
    }
  }
}

/// Puts the tty behind `fd` into raw mode, returning its previous settings
/// so they can be restored. Returns `None` when `fd` is not a tty.
#[cfg(unix)]
fn set_raw_mode(fd: std::os::unix::io::RawFd) -> Option<libc::termios> {
  unsafe {
    let mut termios: libc::termios = std::mem::zeroed();
    if libc::tcgetattr(fd, &mut termios) != 0 {
      return None;
    }
    let original = termios;
    libc::cfmakeraw(&mut termios);
    libc::tcsetattr(fd, libc::TCSANOW, &termios);
    Some(original)
  }
}

/// Installs the splice and starts the tee thread. The thread runs until the
/// real stdin reaches EOF; the process exit ends it otherwise.
///
/// # Errors
///
/// Returns an error if the pty pair or fd duplication fails. Callers should
/// degrade gracefully (clipboard reads then fall back to the cache).
#[cfg(unix)]
pub fn install(sender: Sender<Osc52Reply>) -> std::io::Result<Osc52Splice> {
  use std::os::unix::io::FromRawFd;

  let (master, slave) = unsafe {
    let master = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
    if master < 0 {
      return Err(std::io::Error::last_os_error());
    }
    if libc::grantpt(master) != 0 || libc::unlockpt(master) != 0 {
      let error = std::io::Error::last_os_error();
      libc::close(master);
      return Err(error);
    }
    let mut name = [0_u8; 256];
    if libc::ptsname_r(master, name.as_mut_ptr() as *mut _, name.len()) != 0 {
      let error = std::io::Error::last_os_error();
      libc::close(master);
      return Err(error);
    }
    let slave = libc::open(name.as_ptr() as *const _, libc::O_RDWR | libc::O_NOCTTY);
    if slave < 0 {
      let error = std::io::Error::last_os_error();
      libc::close(master);
      return Err(error);
    }
    // The slave is only a byte transport: raw termios keeps bytes flowing
    // immediately, without canonical buffering or echo.
    let mut termios: libc::termios = std::mem::zeroed();
    if libc::tcgetattr(slave, &mut termios) == 0 {
      libc::cfmakeraw(&mut termios);
      libc::tcsetattr(slave, libc::TCSANOW, &termios);
    }
    (master, slave)
  };

  let saved = unsafe { libc::dup(libc::STDIN_FILENO) };
  if saved < 0 {
    let error = std::io::Error::last_os_error();
    unsafe {
      libc::close(master);
      libc::close(slave);
    }
    return Err(error);
  }
  if unsafe { libc::dup2(slave, libc::STDIN_FILENO) } < 0 {
    let error = std::io::Error::last_os_error();
    unsafe {
      libc::close(master);
      libc::close(slave);
      libc::close(saved);
    }
    return Err(error);
  }
  unsafe { libc::close(slave) };

  // The tee thread reads the real tty through its own dup; the guard owns
  // the original saved fd and restores its termios on drop.
  let tee_fd = unsafe { libc::dup(saved) };
  if tee_fd < 0 {
    let error = std::io::Error::last_os_error();
    unsafe {
      libc::close(master);
      libc::close(saved);
    }
    return Err(error);
  }
  // Crossterm will put the slave (now fd 0) into raw mode, not the real
  // tty, so the real tty must be raw for bytes to flow per keystroke.
  let original = set_raw_mode(saved);

  std::thread::Builder::new()
    .name("zmux-osc52-input".to_owned())
    .spawn(move || {
      let mut input = unsafe { std::fs::File::from_raw_fd(tee_fd) };
      let mut output = unsafe { std::fs::File::from_raw_fd(master) };
      let mut scanner = Osc52Scanner::default();
      let mut buffer = [0_u8; 8192];
      loop {
        use std::io::Read;
        match input.read(&mut buffer) {
          Ok(0) | Err(_) => break,
          Ok(size) => {
            for reply in scanner.feed(&buffer[..size]) {
              if sender.send(reply).is_err() {
                return;
              }
            }
            use std::io::Write;
            if output.write_all(&buffer[..size]).is_err() {
              break;
            }
          }
        }
      }
    })?;
  Ok(Osc52Splice {
    saved_fd: saved,
    original,
  })
}

#[cfg(all(test, unix))]
mod tests {
  use super::set_raw_mode;

  fn open_pty_pair() -> (std::os::unix::io::RawFd, std::os::unix::io::RawFd) {
    unsafe {
      let master = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
      assert!(master >= 0);
      assert_eq!(libc::grantpt(master), 0);
      assert_eq!(libc::unlockpt(master), 0);
      let mut name = [0_u8; 256];
      assert_eq!(libc::ptsname_r(master, name.as_mut_ptr() as *mut _, name.len()), 0);
      let slave = libc::open(name.as_ptr() as *const _, libc::O_RDWR | libc::O_NOCTTY);
      assert!(slave >= 0);
      (master, slave)
    }
  }

  fn lflag(fd: std::os::unix::io::RawFd) -> libc::tcflag_t {
    unsafe {
      let mut termios: libc::termios = std::mem::zeroed();
      assert_eq!(libc::tcgetattr(fd, &mut termios), 0);
      termios.c_lflag
    }
  }

  #[test]
  fn raw_mode_clears_canonical_and_echo_and_restores() {
    let (master, slave) = open_pty_pair();
    let before = lflag(slave);
    assert_ne!(before & (libc::ICANON | libc::ECHO), 0);

    let original = set_raw_mode(slave).expect("slave is a tty");
    assert_eq!(lflag(slave) & (libc::ICANON | libc::ECHO), 0);

    unsafe {
      libc::tcsetattr(slave, libc::TCSANOW, &original);
    }
    assert_eq!(lflag(slave) & (libc::ICANON | libc::ECHO), before & (libc::ICANON | libc::ECHO));
    unsafe {
      libc::close(master);
      libc::close(slave);
    }
  }
}

/// On non-Unix platforms there is no splice; clipboard reads fall back to
/// the cache.
#[cfg(not(unix))]
pub fn install(_sender: Sender<Osc52Reply>) -> std::io::Result<Osc52Splice> {
  Err(std::io::Error::new(
    std::io::ErrorKind::Unsupported,
    "OSC 52 input splice is only available on Unix",
  ))
}
