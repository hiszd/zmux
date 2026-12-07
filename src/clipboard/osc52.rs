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

  /// Encodes an OSC 52 clipboard-read query for `selection` (`c` for the
  /// clipboard, `p` for the primary selection).
  pub fn encode_query(selection: char) -> String { format!("\x1b]52;{selection};?\x1b\\") }

  /// Writes an OSC 52 clipboard-read query for `selection` to stdout. The
  /// outer terminal's reply arrives on stdin and is picked up by
  /// [`Osc52Scanner`].
  pub fn write_query(selection: char) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    stdout.write_all(Self::encode_query(selection).as_bytes())?;
    stdout.flush()
  }
}

/// Incremental scanner for OSC 52 clipboard-read replies in a byte stream.
///
/// Replies look like `ESC ] 52 ; <selection> ; <base64> (BEL | ESC \)` and
/// may be split across reads or interleaved with ordinary input bytes, which
/// are ignored. Malformed replies are skipped.
#[derive(Default)]
pub struct Osc52Scanner {
  buffer: Vec<u8>,
}

const OSC52_START: &[u8] = b"\x1b]52;";

impl Osc52Scanner {
  /// Feeds bytes and returns every complete reply found, as
  /// `(selection, decoded text)` pairs.
  pub fn feed(&mut self, bytes: &[u8]) -> Vec<(char, String)> {
    self.buffer.extend_from_slice(bytes);
    let mut replies = Vec::new();
    loop {
      let Some(start) = find_subslice(&self.buffer, OSC52_START) else {
        // No introducer left; retain only a trailing partial introducer.
        let keep = (1..OSC52_START.len())
          .rev()
          .find(|&len| self.buffer.ends_with(&OSC52_START[..len]))
          .unwrap_or(0);
        self.buffer.drain(..self.buffer.len() - keep);
        break;
      };
      let payload_start = start + OSC52_START.len();
      let Some((payload_end, terminator_len)) = find_terminator(&self.buffer[payload_start..])
      else {
        // Incomplete reply split across reads; retain it for the next feed.
        self.buffer.drain(..start);
        break;
      };
      let payload = &self.buffer[payload_start..payload_start + payload_end];
      if let Some(reply) = decode_reply(payload) {
        replies.push(reply);
      }
      self
        .buffer
        .drain(..payload_start + payload_end + terminator_len);
    }
    replies
  }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
  haystack
    .windows(needle.len())
    .position(|window| window == needle)
}

/// Finds the OSC terminator (BEL or ST) and returns its offset and length.
fn find_terminator(bytes: &[u8]) -> Option<(usize, usize)> {
  bytes
    .iter()
    .position(|byte| *byte == 0x07 || *byte == 0x1b)
    .map(|offset| {
      if bytes[offset] == 0x07 {
        (offset, 1)
      } else {
        (offset, 2)
      }
    })
}

/// Decodes a reply payload of the form `<selection>;<base64>`.
fn decode_reply(payload: &[u8]) -> Option<(char, String)> {
  let separator = payload.iter().position(|byte| *byte == b';')?;
  let (selection, encoded) = payload.split_at(separator);
  let encoded = &encoded[1..];
  let selection = selection.first().copied().unwrap_or(b'c');
  let text = STANDARD.decode(encoded).ok()?;
  Some((selection as char, String::from_utf8_lossy(&text).into_owned()))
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
  fn encodes_read_query_for_selection() {
    assert_eq!(Osc52Clipboard::encode_query('c'), "\x1b]52;c;?\x1b\\");
    assert_eq!(Osc52Clipboard::encode_query('p'), "\x1b]52;p;?\x1b\\");
  }

  #[test]
  fn scanner_extracts_replies_and_ignores_other_bytes() {
    let mut scanner = Osc52Scanner::default();
    let replies = scanner.feed(b"abc\x1b]52;c;aGVsbG8=\x07def\x1b]52;p;aGk=\x1b\\");
    assert_eq!(replies, vec![('c', "hello".to_owned()), ('p', "hi".to_owned())]);
  }

  #[test]
  fn scanner_handles_split_and_malformed_replies() {
    let mut scanner = Osc52Scanner::default();
    assert!(scanner.feed(b"\x1b]52;c;aGVsb").is_empty());
    let replies = scanner.feed(b"G8=\x07");
    assert_eq!(replies, vec![('c', "hello".to_owned())]);
    let replies = scanner.feed(b"\x1b]52;c;!!!not-base64!!!\x07\x1b]52;c;PQ==\x07");
    assert_eq!(replies, vec![('c', "=".to_owned())]);
  }

  #[test]
  fn read_is_unsupported() {
    assert_eq!(Osc52Clipboard.read().unwrap_err().kind(), io::ErrorKind::Unsupported);
  }
}
