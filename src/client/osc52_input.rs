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

/// Installs the splice and starts the tee thread. The thread runs until the
/// real stdin reaches EOF; the process exit ends it otherwise.
///
/// # Errors
///
/// Returns an error if the pty pair or fd duplication fails. Callers should
/// degrade gracefully (clipboard reads then fall back to the cache).
#[cfg(unix)]
pub fn install(sender: Sender<Osc52Reply>) -> std::io::Result<()> {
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

  std::thread::Builder::new()
    .name("zmux-osc52-input".to_owned())
    .spawn(move || {
      let mut input = unsafe { std::fs::File::from_raw_fd(saved) };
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
  Ok(())
}

/// On non-Unix platforms there is no splice; clipboard reads fall back to
/// the cache.
#[cfg(not(unix))]
pub fn install(_sender: Sender<Osc52Reply>) -> std::io::Result<()> {
  Err(std::io::Error::new(
    std::io::ErrorKind::Unsupported,
    "OSC 52 input splice is only available on Unix",
  ))
}
