use std::io::{
  self,
  Write,
};

use base64::{
  Engine,
  engine::general_purpose::STANDARD,
};

use super::ClipboardProvider;

/// Clipboard provider that forwards text to the outer terminal as OSC 52.
///
/// Writing the sequence to the Client's stdout makes it traverse SSH (or any
/// other transport carrying the Client's terminal) to the user's terminal
/// emulator, which is responsible for placing the text on the local system
/// clipboard. Reading is not supported: most terminal emulators gate or
/// ignore OSC 52 read queries.
#[derive(Clone, Copy, Default)]
pub struct Osc52Clipboard;

impl Osc52Clipboard {
  /// Encodes `text` as an OSC 52 clipboard-set sequence.
  pub fn encode(text: &str) -> String {
    format!("\x1b]52;c;{}\x07", STANDARD.encode(text.as_bytes()))
  }
}

impl ClipboardProvider for Osc52Clipboard {
  fn read(&self) -> io::Result<String> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "OSC 52 clipboard read is not supported"))
  }

  fn write(&self, text: &str) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    stdout.write_all(Self::encode(text).as_bytes())?;
    stdout.flush()
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn encodes_clipboard_selection_as_osc52() {
    assert_eq!(Osc52Clipboard::encode("hello"), "\x1b]52;c;aGVsbG8=\x07");
  }

  #[test]
  fn read_is_unsupported() {
    assert_eq!(Osc52Clipboard.read().unwrap_err().kind(), io::ErrorKind::Unsupported);
  }
}
