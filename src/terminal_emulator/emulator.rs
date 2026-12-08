use std::{
  cell::RefCell,
  io::Write,
  rc::Rc,
  sync::Arc,
};

use alacritty_terminal::{
  event::{
    Event,
    EventListener,
    WindowSize,
  },
  grid::{
    Dimensions,
    Grid,
  },
  term::{
    Config,
    Osc52,
    Term,
    cell::Cell,
  },
  vte::ansi::Processor,
};

struct TerminalSize {
  rows: usize,
  columns: usize,
}

impl Dimensions for TerminalSize {
  fn total_lines(&self) -> usize { self.rows + 10_000 }
  fn screen_lines(&self) -> usize { self.rows }
  fn columns(&self) -> usize { self.columns }
}

#[derive(Clone, Default)]
pub struct EventProxy {
  events: Rc<RefCell<Vec<Event>>>,
}

impl EventListener for EventProxy {
  fn send_event(&self, event: Event) { self.events.borrow_mut().push(event); }
}

type ClipboardFormatter = Arc<dyn Fn(&str) -> String + Sync + Send + 'static>;

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
  haystack
    .windows(needle.len())
    .position(|window| window == needle)
}

fn hex_encode(bytes: &[u8]) -> String {
  const HEX: &[u8; 16] = b"0123456789abcdef";
  let mut encoded = String::with_capacity(bytes.len() * 2);
  for byte in bytes {
    encoded.push(HEX[(byte >> 4) as usize] as char);
    encoded.push(HEX[(byte & 0x0f) as usize] as char);
  }
  encoded
}

fn hex_decode(text: &[u8]) -> Option<Vec<u8>> {
  if text.len() % 2 != 0 {
    return None;
  }
  let digit = |byte: u8| match byte {
    b'0'..=b'9' => Some(byte - b'0'),
    b'a'..=b'f' => Some(byte - b'a' + 10),
    b'A'..=b'F' => Some(byte - b'A' + 10),
    _ => None,
  };
  text
    .chunks_exact(2)
    .map(|chunk| Some((digit(chunk[0])? << 4) | digit(chunk[1])?))
    .collect()
}

/// The kind of pointer activity a PTY application must have requested.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseActivity {
  /// Button presses, releases, and wheel notches (`?1000h` and above).
  Button,
  /// Motion while a button is held (`?1002h` and above).
  Drag,
  /// Motion with no button held (`?1003h`).
  Motion,
}

/// A linear text selection in pane-local, 0-based `(row, column)` cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TerminalSelection {
  pub anchor: (u16, u16),
  pub focus: (u16, u16),
}

impl TerminalSelection {
  /// Returns the selection endpoints in reading order, both inclusive.
  pub fn ordered(&self) -> ((u16, u16), (u16, u16)) {
    if self.anchor <= self.focus {
      (self.anchor, self.focus)
    } else {
      (self.focus, self.anchor)
    }
  }

  pub fn contains(&self, row: u16, column: u16) -> bool {
    let (start, end) = self.ordered();
    (row, column) >= start && (row, column) <= end
  }
}

/// One mouse report, using 0-based pane-local cell coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MouseReport {
  pub activity: MouseActivity,
  /// Button code with modifier and motion bits already applied.
  pub code: u8,
  pub release: bool,
  pub column: u16,
  pub row: u16,
}

/// A clipboard-read request from an application: the OSC 52 selection it
/// targets (`c` for the clipboard, `p` for the primary selection) and the
/// formatter that encodes the reply for the application.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClipboardLoadRequest {
  pub selection: char,
}

#[derive(Default)]
pub struct EmulatorEvents {
  pub title: Option<String>,
  pub clipboard_stores: Vec<String>,
  pub clipboard_loads: Vec<(ClipboardLoadRequest, ClipboardFormatter)>,
  /// Latest OSC 7501 program-status report (root record), if one arrived.
  pub program_status: Option<ProgramStatusReport>,
}

/// One OSC 7501 program-status report for the terminal's root record.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProgramStatusReport {
  /// `idle`, `working`, `done`, `blocked`, `error`, or `clear`.
  pub state: String,
  /// `app` key, when reported.
  pub app: Option<String>,
  /// `kind` key, when reported with `blocked`.
  pub kind: Option<String>,
  /// Decoded `msg` key, when reported.
  pub message: Option<String>,
}

/// terminfo `Ms` capability value advertising OSC 52 clipboard forwarding:
/// set the clipboard selection (`%p1`) to the base64 text (`%p2`).
const MS_CAPABILITY: &str = "\x1b]52;%p1%s;%p2%s\x07";
/// XTGETTCAP query introducer (`ESC P + q`).
const XTGETTCAP_START: &[u8] = b"\x1bP+q";
/// XTVERSION query (`CSI > q`).
const XTVERSION_QUERY: &[u8] = b"\x1b[>q";
/// OSC 7501 (Program Status) report introducer.
const PROGRAM_STATUS_START: &[u8] = b"\x1b]7501;";
/// Feature-detection reply for OSC 7501 queries.
const PROGRAM_STATUS_REPLY: &[u8] =
  b"\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\";
/// Maximum OSC 7501 sequence size (whole sequence, per the protocol).
const PROGRAM_STATUS_MAX: usize = 4096;

pub struct TerminalEmulator {
  term: Term<EventProxy>,
  parser: Processor,
  events: EventProxy,
  title: Option<String>,
  /// Whether OSC 52 clipboard forwarding is offered to applications, as
  /// advertised in response to XTGETTCAP `Ms` and XTVERSION queries.
  osc52_advertised: bool,
  /// Trailing bytes of a capability query split across `process` calls.
  query_buffer: Vec<u8>,
  /// Trailing bytes of an OSC 7501 sequence split across `process` calls.
  status_buffer: Vec<u8>,
  /// Latest OSC 7501 report awaiting delivery in the next `EmulatorEvents`.
  program_status: Option<ProgramStatusReport>,
}

impl TerminalEmulator {
  pub fn new(rows: u16, columns: u16) -> Self {
    let events = EventProxy::default();
    let config = Config {
      scrolling_history: 10_000,
      osc52: Osc52::CopyPaste,
      ..Config::default()
    };
    let size = TerminalSize {
      rows: rows as usize,
      columns: columns as usize,
    };
    Self {
      term: Term::new(config, &size, events.clone()),
      parser: Processor::new(),
      events,
      title: None,
      osc52_advertised: false,
      query_buffer: Vec::new(),
      status_buffer: Vec::new(),
      program_status: None,
    }
  }

  pub fn process(
    &mut self,
    bytes: &[u8],
    writer: &mut dyn Write,
  ) -> std::io::Result<EmulatorEvents> {
    self.handle_capability_queries(bytes, writer)?;
    self.handle_program_status(bytes, writer);
    self.parser.advance(&mut self.term, bytes);
    let mut events = EmulatorEvents::default();
    for event in self.events.events.borrow_mut().drain(..) {
      match event {
        Event::PtyWrite(text) => {
          // Alacritty answers DA1 with the fixed "?6c" (VT410). When OSC 52
          // forwarding is offered, append parameter 52, the DA1 convention
          // Neovim (and other applications) use to detect OSC 52 support
          // without an XTGETTCAP fallback query.
          let text = if self.osc52_advertised && text == "\x1b[?6c" {
            "\x1b[?6;52c".to_owned()
          } else {
            text
          };
          writer.write_all(text.as_bytes())?;
        }
        Event::Title(title) => {
          self.title = Some(title.clone());
          events.title = Some(title);
        }
        Event::ResetTitle => {
          self.title = None;
          events.title = Some(String::new());
        }
        Event::TextAreaSizeRequest(format) => {
          let response = format(WindowSize {
            num_lines: self.term.screen_lines() as u16,
            num_cols: self.term.columns() as u16,
            cell_width: 0,
            cell_height: 0,
          });
          writer.write_all(response.as_bytes())?;
        }
        Event::ClipboardStore(_, text) => events.clipboard_stores.push(text),
        Event::ClipboardLoad(kind, format) => {
          let selection = match kind {
            alacritty_terminal::term::ClipboardType::Clipboard => 'c',
            alacritty_terminal::term::ClipboardType::Selection => 'p',
          };
          events
            .clipboard_loads
            .push((ClipboardLoadRequest { selection }, format));
        }
        Event::ColorRequest(_, _)
        | Event::MouseCursorDirty
        | Event::CursorBlinkingChange
        | Event::Wakeup
        | Event::Bell
        | Event::Exit
        | Event::ChildExit(_) => {}
      }
    }
    if let Some(report) = self.program_status.take() {
      events.program_status = Some(report);
    }
    Ok(events)
  }

  /// Sets whether OSC 52 clipboard forwarding is advertised to applications
  /// (DA1 parameter 52, XTGETTCAP `Ms`, and XTVERSION identity).
  pub fn set_osc52_advertised(&mut self, advertised: bool) { self.osc52_advertised = advertised; }

  /// Answers XTGETTCAP and XTVERSION queries, which Alacritty does not
  /// implement. This is how applications such as Neovim learn that the
  /// terminal offers OSC 52 (`Ms`) forwarding, and that it is `zmux`.
  fn handle_capability_queries(
    &mut self,
    bytes: &[u8],
    writer: &mut dyn Write,
  ) -> std::io::Result<()> {
    self.query_buffer.extend_from_slice(bytes);
    let mut buffer = std::mem::take(&mut self.query_buffer);
    loop {
      let Some(start) = find_subslice(&buffer, XTGETTCAP_START) else {
        break;
      };
      let payload_start = start + XTGETTCAP_START.len();
      let Some(end_offset) = find_subslice(&buffer[payload_start..], b"\x1b\\") else {
        // Incomplete query split across calls; retain it for the next chunk.
        buffer.drain(..start);
        self.query_buffer = buffer;
        return Ok(());
      };
      let payload_end = payload_start + end_offset;
      let response = self.xtgettcap_response(&buffer[payload_start..payload_end]);
      buffer.drain(..payload_end + 2);
      writer.write_all(&response)?;
    }
    if self.osc52_advertised && find_subslice(&buffer, XTVERSION_QUERY).is_some() {
      writer.write_all(format!("\x1b>zmux;{}y", env!("CARGO_PKG_VERSION")).as_bytes())?;
    }
    // Retain only a trailing partial query introducer for the next chunk.
    let keep = (1..XTGETTCAP_START.len())
      .rev()
      .find(|&len| buffer.ends_with(&XTGETTCAP_START[..len]))
      .unwrap_or(0);
    buffer.drain(..buffer.len() - keep);
    self.query_buffer = buffer;
    Ok(())
  }

  /// Scans output for OSC 7501 (Program Status) sequences, which the
  /// terminal parser does not surface as events. Only root-record reports
  /// are kept; reports addressing a named record (`id` key) are ignored.
  /// Feature-detection queries (`?`) are answered; malformed reports and
  /// reports over the size limit are discarded whole, per the protocol.
  fn handle_program_status(&mut self, bytes: &[u8], writer: &mut dyn Write) {
    self.status_buffer.extend_from_slice(bytes);
    let mut buffer = std::mem::take(&mut self.status_buffer);
    loop {
      let Some(start) = find_subslice(&buffer, PROGRAM_STATUS_START) else {
        break;
      };
      let body_start = start + PROGRAM_STATUS_START.len();
      // The body ends at ST (ESC \) or BEL; either may be split across calls.
      let mut end = None;
      let mut scan = body_start;
      while scan < buffer.len() {
        if buffer[scan] == 0x07 {
          end = Some((scan, scan + 1));
          break;
        }
        if buffer[scan] == 0x1b && scan + 1 < buffer.len() && buffer[scan + 1] == b'\\' {
          end = Some((scan, scan + 2));
          break;
        }
        scan += 1;
      }
      let Some((body_end, next)) = end else {
        if buffer.len() - start > PROGRAM_STATUS_MAX {
          buffer.drain(..start + PROGRAM_STATUS_MAX);
          continue;
        }
        // Incomplete sequence; retain it for the next chunk.
        buffer.drain(..start);
        self.status_buffer = buffer;
        return;
      };
      let body = buffer[body_start..body_end].to_vec();
      buffer.drain(..next);
      if body.as_slice() == b"?" {
        let _ = writer.write_all(PROGRAM_STATUS_REPLY);
        continue;
      }
      if body.len() + PROGRAM_STATUS_START.len() + 2 > PROGRAM_STATUS_MAX {
        continue;
      }
      if let Some(report) = parse_program_status(&body) {
        self.program_status = Some(report);
      }
    }
    // Retain only a trailing partial introducer for the next chunk.
    let keep = (1..PROGRAM_STATUS_START.len())
      .rev()
      .find(|&len| buffer.ends_with(&PROGRAM_STATUS_START[..len]))
      .unwrap_or(0);
    buffer.drain(..buffer.len() - keep);
    self.status_buffer = buffer;
  }

  /// Builds the XTGETTCAP response (`DCS 1 + r <hex> ST`) for a hex-encoded
  /// query payload of `;`-separated capability names. Only `Ms` has a value;
  /// every other capability is reported as unsupported (empty value).
  fn xtgettcap_response(&self, payload: &[u8]) -> Vec<u8> {
    let names = hex_decode(payload).unwrap_or_default();
    let mut entries = Vec::new();
    for name in names.split(|byte| *byte == b';') {
      let name = String::from_utf8_lossy(name);
      let value = if name == "Ms" && self.osc52_advertised {
        MS_CAPABILITY
      } else {
        ""
      };
      entries.push(format!("{name}={value}"));
    }
    let body = entries.join(";");
    let mut response = b"\x1bP1+r".to_vec();
    response.extend_from_slice(hex_encode(body.as_bytes()).as_bytes());
    response.extend_from_slice(b"\x1b\\");
    response
  }

  pub fn resize(&mut self, rows: u16, columns: u16) {
    self.term.resize(TerminalSize {
      rows: rows as usize,
      columns: columns as usize,
    });
  }

  pub fn grid(&self) -> &Grid<Cell> { self.term.grid() }

  pub fn snapshot_replay(&self) -> Vec<u8> {
    let mut bytes = b"\x1b[2J\x1b[H".to_vec();
    // Re-enable mouse modes so a newly attached client forwards pointer events
    // exactly as the application requested.
    let mode = self.term.mode();
    let mouse_modes = [
      (alacritty_terminal::term::TermMode::MOUSE_REPORT_CLICK, "\x1b[?1000h"),
      (alacritty_terminal::term::TermMode::MOUSE_DRAG, "\x1b[?1002h"),
      (alacritty_terminal::term::TermMode::MOUSE_MOTION, "\x1b[?1003h"),
      (alacritty_terminal::term::TermMode::SGR_MOUSE, "\x1b[?1006h"),
    ];
    for (flag, sequence) in mouse_modes {
      if mode.contains(flag) {
        bytes.extend_from_slice(sequence.as_bytes());
      }
    }
    for row in 0..self.term.screen_lines() {
      for column in 0..self.term.columns() {
        let cell = &self.term.grid()[alacritty_terminal::index::Line(row as i32)]
          [alacritty_terminal::index::Column(column)];
        if !cell
          .flags
          .contains(alacritty_terminal::term::cell::Flags::WIDE_CHAR_SPACER)
        {
          let mut encoded = [0; 4];
          bytes.extend_from_slice(cell.c.encode_utf8(&mut encoded).as_bytes());
        }
      }
      if row + 1 < self.term.screen_lines() {
        bytes.push(b'\n');
      }
    }
    bytes
  }

  pub fn size(&self) -> (u16, u16) { (self.term.screen_lines() as u16, self.term.columns() as u16) }

  pub fn cursor_visible(&self) -> bool {
    self
      .term
      .mode()
      .contains(alacritty_terminal::term::TermMode::SHOW_CURSOR)
  }

  /// Encodes a mouse report in SGR form when the application enabled mouse
  /// reporting for this activity. Returns `None` when the mode is off.
  pub fn encode_mouse(&self, report: MouseReport) -> Option<Vec<u8>> {
    let mode = self.term.mode();
    let enabled = match report.activity {
      MouseActivity::Button => mode.intersects(
        alacritty_terminal::term::TermMode::MOUSE_REPORT_CLICK
          | alacritty_terminal::term::TermMode::MOUSE_DRAG
          | alacritty_terminal::term::TermMode::MOUSE_MOTION,
      ),
      MouseActivity::Drag => mode.intersects(
        alacritty_terminal::term::TermMode::MOUSE_DRAG
          | alacritty_terminal::term::TermMode::MOUSE_MOTION,
      ),
      MouseActivity::Motion => mode.contains(alacritty_terminal::term::TermMode::MOUSE_MOTION),
    };
    if !enabled {
      return None;
    }
    let final_byte = if report.release { 'm' } else { 'M' };
    let column = u32::from(report.column).saturating_add(1);
    let row = u32::from(report.row).saturating_add(1);
    Some(format!("\x1b[<{};{column};{row}{final_byte}", report.code).into_bytes())
  }

  /// Returns the text under a selection, one line per screen row.
  pub fn selected_text(&self, selection: TerminalSelection) -> String {
    let (start, end) = selection.ordered();
    let columns = self.term.columns();
    let last_row = (end.0 as usize).min(self.term.screen_lines().saturating_sub(1));
    let mut lines = Vec::new();
    for row in start.0 as usize..=last_row {
      let first = if row == start.0 as usize {
        start.1 as usize
      } else {
        0
      };
      let last = if row == end.0 as usize {
        end.1 as usize
      } else {
        columns
      };
      let mut line = String::new();
      for column in first..columns.min(last.saturating_add(1)) {
        let cell = &self.term.grid()[alacritty_terminal::index::Line(row as i32)]
          [alacritty_terminal::index::Column(column)];
        if !cell
          .flags
          .contains(alacritty_terminal::term::cell::Flags::WIDE_CHAR_SPACER)
        {
          line.push(cell.c);
        }
      }
      lines.push(line.trim_end().to_owned());
    }
    lines.join("\n")
  }

  /// Returns the terminal's text: scrollback followed by the visible
  /// screen, one line per row. With `trim`, trailing blank lines are
  /// removed; with `unwrap`, lines the terminal soft-wrapped are joined.
  pub fn capture_text(&self, trim: bool, unwrap: bool) -> String {
    use alacritty_terminal::grid::Dimensions as _;
    let grid = self.term.grid();
    let history = grid.history_size() as i32;
    let screen = grid.screen_lines() as i32;
    let columns = grid.columns();
    let mut lines: Vec<String> = Vec::new();
    let mut wrapped = false;
    for index in -history..screen {
      let row = &grid[alacritty_terminal::index::Line(index)];
      let mut line = String::new();
      for column in 0..columns {
        let cell = &row[alacritty_terminal::index::Column(column)];
        if !cell
          .flags
          .contains(alacritty_terminal::term::cell::Flags::WIDE_CHAR_SPACER)
        {
          line.push(cell.c);
        }
      }
      let line = line.trim_end().to_owned();
      let is_wrapped = row[alacritty_terminal::index::Column(columns - 1)]
        .flags
        .contains(alacritty_terminal::term::cell::Flags::WRAPLINE);
      if wrapped && unwrap {
        lines
          .last_mut()
          .expect("wrapped line follows a line")
          .push_str(&line);
      } else {
        lines.push(line);
      }
      wrapped = is_wrapped;
    }
    if trim {
      while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
      }
    }
    lines.join("\n")
  }

  pub fn encode_paste(&self, text: &str) -> Vec<u8> {
    if self
      .term
      .mode()
      .contains(alacritty_terminal::term::TermMode::BRACKETED_PASTE)
    {
      let mut bytes = Vec::with_capacity(text.len() + 12);
      bytes.extend_from_slice(b"\x1b[200~");
      bytes.extend_from_slice(text.as_bytes());
      bytes.extend_from_slice(b"\x1b[201~");
      bytes
    } else {
      text.as_bytes().to_vec()
    }
  }
}

/// Parses an OSC 7501 report body (`key=value` pairs separated by `:`).
///
/// Returns `None` for reports that must be discarded whole: missing or
/// unrecognized `state`, undecodable base64 `msg`, control characters in
/// decoded text, or a named (`id`) record, which this implementation does
/// not track. Unknown keys are ignored, per the protocol.
fn parse_program_status(body: &[u8]) -> Option<ProgramStatusReport> {
  use base64::Engine as _;
  let mut state: Option<String> = None;
  let mut app: Option<String> = None;
  let mut kind: Option<String> = None;
  let mut message: Option<String> = None;
  for pair in body.split(|byte| *byte == b':') {
    let Some(eq) = pair.iter().position(|byte| *byte == b'=') else {
      continue;
    };
    let key = &pair[..eq];
    let value = &pair[eq + 1..];
    if key.is_empty() || !key.iter().all(|byte| byte.is_ascii_lowercase()) {
      continue;
    }
    if !value
      .iter()
      .all(|byte| byte.is_ascii_alphanumeric() || b"_.,+/=-".contains(byte))
    {
      continue;
    }
    let value = std::str::from_utf8(value).ok()?.to_owned();
    match key {
      b"state" => state = Some(value),
      b"app" => app = Some(value),
      b"kind" => kind = Some(value),
      b"msg" => {
        let mut padded = value.clone().into_bytes();
        while padded.len() % 4 != 0 {
          padded.push(b'=');
        }
        let decoded = base64::engine::general_purpose::STANDARD
          .decode(&padded)
          .ok()?;
        let text = String::from_utf8(decoded).ok()?;
        if text.chars().any(char::is_control) {
          return None;
        }
        message = Some(text);
      }
      b"id" => return None,
      _ => {}
    }
  }
  let state = state?;
  if !matches!(state.as_str(), "idle" | "working" | "done" | "blocked" | "error" | "clear") {
    return None;
  }
  Some(ProgramStatusReport {
    state,
    app,
    kind,
    message,
  })
}

#[cfg(test)]
mod tests {
  use super::{
    MouseActivity,
    MouseReport,
    TerminalEmulator,
    TerminalSelection,
  };

  // Developer approved: do not remove.
  #[test]
  fn primary_device_attributes_query_returns_expected_response() {
    let mut terminal = TerminalEmulator::new(24, 80);
    let mut response = Vec::new();
    terminal
      .process(b"\x1b[c", &mut response)
      .expect("process query");
    assert_eq!(response.as_slice(), b"\x1b[?6c");
  }

  // Developer approved: do not remove.
  #[test]
  fn device_status_queries_are_answered() {
    let mut terminal = TerminalEmulator::new(24, 80);
    let mut response = Vec::new();
    terminal
      .process(b"\x1b[5n", &mut response)
      .expect("process query");
    assert!(response.windows(4).any(|bytes| bytes == b"\x1b[0n"));
  }

  // Developer approved: do not remove.
  #[test]
  fn resize_and_wide_character_geometry_are_preserved() {
    let mut terminal = TerminalEmulator::new(2, 4);
    terminal.resize(3, 8);
    assert_eq!(terminal.size(), (3, 8));
    terminal
      .process("界".as_bytes(), &mut std::io::sink())
      .expect("process text");
    assert!(
      terminal.grid()[alacritty_terminal::index::Line(0)][alacritty_terminal::index::Column(0)]
        .flags
        .contains(alacritty_terminal::term::cell::Flags::WIDE_CHAR)
    );
  }

  // Developer approved: do not remove.
  #[test]
  fn alternate_screen_is_rendered_by_the_same_terminal() {
    let mut terminal = TerminalEmulator::new(2, 10);
    terminal
      .process(b"main", &mut std::io::sink())
      .expect("process main");
    terminal
      .process(b"\x1b[?1049halt\x1b[?1049l", &mut std::io::sink())
      .expect("process alternate screen");
    assert_eq!(
      terminal.grid()[alacritty_terminal::index::Line(0)][alacritty_terminal::index::Column(0)].c,
      'm'
    );
  }

  // Developer approved: do not remove.
  #[test]
  fn paste_is_wrapped_only_when_the_application_enabled_bracketed_paste() {
    let mut terminal = TerminalEmulator::new(24, 80);
    assert_eq!(terminal.encode_paste("hello"), b"hello");

    terminal
      .process(b"\x1b[?2004h", &mut Vec::new())
      .expect("enable bracketed paste mode");
    assert_eq!(terminal.encode_paste("hello"), b"\x1b[200~hello\x1b[201~");

    terminal
      .process(b"\x1b[?2004l", &mut Vec::new())
      .expect("disable bracketed paste mode");
    assert_eq!(terminal.encode_paste("hello"), b"hello");
  }

  #[test]
  fn mouse_reports_are_encoded_only_for_the_activity_the_application_requested() {
    let report = |activity| MouseReport {
      activity,
      code: 64,
      release: false,
      column: 4,
      row: 2,
    };
    let mut terminal = TerminalEmulator::new(24, 80);
    assert_eq!(terminal.encode_mouse(report(MouseActivity::Button)), None);

    terminal
      .process(b"\x1b[?1000h\x1b[?1006h", &mut Vec::new())
      .expect("enable button reporting");
    assert_eq!(
      terminal.encode_mouse(report(MouseActivity::Button)),
      Some(b"\x1b[<64;5;3M".to_vec())
    );
    assert_eq!(terminal.encode_mouse(report(MouseActivity::Drag)), None);
    assert_eq!(terminal.encode_mouse(report(MouseActivity::Motion)), None);

    terminal
      .process(b"\x1b[?1003h", &mut Vec::new())
      .expect("enable motion reporting");
    assert!(terminal.encode_mouse(report(MouseActivity::Drag)).is_some());
    assert!(
      terminal
        .encode_mouse(report(MouseActivity::Motion))
        .is_some()
    );
  }

  #[test]
  fn selected_text_spans_rows_in_either_direction() {
    let mut terminal = TerminalEmulator::new(4, 12);
    terminal
      .process(b"hello world\r\nsecond", &mut Vec::new())
      .expect("write two rows");
    let forward = TerminalSelection {
      anchor: (0, 6),
      focus: (1, 5),
    };
    let backward = TerminalSelection {
      anchor: (1, 5),
      focus: (0, 6),
    };
    assert_eq!(terminal.selected_text(forward), "world\nsecond");
    assert_eq!(terminal.selected_text(backward), "world\nsecond");
  }

  #[test]
  fn snapshot_replay_restores_mouse_modes_for_new_clients() {
    let report = MouseReport {
      activity: MouseActivity::Button,
      code: 0,
      release: false,
      column: 0,
      row: 0,
    };
    let mut source = TerminalEmulator::new(4, 12);
    source
      .process(b"\x1b[?1000h\x1b[?1006h", &mut Vec::new())
      .expect("enable mouse reporting");
    let mut replica = TerminalEmulator::new(4, 12);
    replica
      .process(&source.snapshot_replay(), &mut Vec::new())
      .expect("replay snapshot");
    assert_eq!(replica.encode_mouse(report), Some(b"\x1b[<0;1;1M".to_vec()));
  }

  #[test]
  fn da1_advertises_osc52_only_when_offered() {
    let mut terminal = TerminalEmulator::new(24, 80);
    let mut response = Vec::new();
    terminal
      .process(b"\x1b[c", &mut response)
      .expect("process query");
    assert_eq!(response.as_slice(), b"\x1b[?6c");

    terminal.set_osc52_advertised(true);
    let mut response = Vec::new();
    terminal
      .process(b"\x1b[c", &mut response)
      .expect("process query");
    assert_eq!(response.as_slice(), b"\x1b[?6;52c");
  }

  #[test]
  fn xtgettcap_advertises_ms_only_when_osc52_is_offered() {
    // XTGETTCAP query for the hex encoding of "Ms".
    let query = b"\x1bP+q4d73\x1b\\";
    let mut terminal = TerminalEmulator::new(2, 10);
    let mut response = Vec::new();
    terminal
      .process(query, &mut response)
      .expect("process query");
    // "Ms=" (empty value) when not advertised.
    assert_eq!(response, b"\x1bP1+r4d733d\x1b\\");

    terminal.set_osc52_advertised(true);
    let mut response = Vec::new();
    terminal
      .process(query, &mut response)
      .expect("process query");
    // "Ms=<MS_CAPABILITY>" when advertised.
    let expected_body = format!("Ms={}", super::MS_CAPABILITY);
    let mut expected = b"\x1bP1+r".to_vec();
    expected.extend_from_slice(super::hex_encode(expected_body.as_bytes()).as_bytes());
    expected.extend_from_slice(b"\x1b\\");
    assert_eq!(response, expected);
  }

  #[test]
  fn xtversion_identifies_zmux_only_when_advertised() {
    let mut terminal = TerminalEmulator::new(2, 10);
    let mut response = Vec::new();
    terminal
      .process(b"\x1b[>q", &mut response)
      .expect("process query");
    assert!(response.is_empty());

    terminal.set_osc52_advertised(true);
    let mut response = Vec::new();
    terminal
      .process(b"\x1b[>q", &mut response)
      .expect("process query");
    assert_eq!(response, format!("\x1b>zmux;{}y", env!("CARGO_PKG_VERSION")).into_bytes());
  }

  #[test]
  fn title_events_are_reported() {
    let mut terminal = TerminalEmulator::new(2, 10);
    let mut response = Vec::new();
    assert_eq!(
      terminal
        .process(b"\x1b]2;editor\x07", &mut response)
        .unwrap()
        .title,
      Some("editor".into())
    );
  }

  #[test]
  fn capture_text_includes_screen_and_history() {
    let mut terminal = TerminalEmulator::new(2, 20);
    // Three lines in a two-row terminal: the first scrolls into history.
    terminal
      .process(b"first\r\nsecond\r\nthird", &mut Vec::new())
      .expect("write three rows");
    let text = terminal.capture_text(false, false);
    assert!(text.contains("first"), "capture: {text:?}");
    assert!(text.contains("third"), "capture: {text:?}");
    let trimmed = terminal.capture_text(true, false);
    assert!(!trimmed.ends_with('\n'));
  }

  #[test]
  fn capture_text_unwraps_soft_wrapped_lines() {
    let mut terminal = TerminalEmulator::new(4, 5);
    terminal
      .process(b"abcdefghij", &mut Vec::new())
      .expect("write wrapped text");
    let wrapped = terminal.capture_text(false, false);
    assert!(wrapped.contains("abcde\nfghij"), "wrapped: {wrapped:?}");
    let unwrapped = terminal.capture_text(false, true);
    assert!(unwrapped.contains("abcdefghij"), "unwrapped: {unwrapped:?}");
  }

  #[test]
  fn program_status_reports_are_parsed() {
    let mut terminal = TerminalEmulator::new(4, 20);
    let mut sink = Vec::new();
    // state=blocked:kind=permission:app=terraform:msg=QXBwbHkgMyB0byBhZGQ=
    let events = terminal
      .process(
        b"\x1b]7501;state=blocked:kind=permission:app=terraform:msg=QXBwbHkgMyB0byBhZGQ=\x1b\\",
        &mut sink,
      )
      .expect("process report");
    let report = events.program_status.expect("report");
    assert_eq!(report.state, "blocked");
    assert_eq!(report.kind.as_deref(), Some("permission"));
    assert_eq!(report.app.as_deref(), Some("terraform"));
    assert_eq!(report.message.as_deref(), Some("Apply 3 to add"));
  }

  #[test]
  fn program_status_queries_are_answered_and_malformed_reports_ignored() {
    let mut terminal = TerminalEmulator::new(4, 20);
    let mut response = Vec::new();
    terminal
      .process(b"\x1b]7501;?\x07", &mut response)
      .expect("process query");
    assert!(response.starts_with(b"\x1b]7501;?"));
    // Unknown state and named records are ignored.
    for sequence in [
      &b"\x1b]7501;state=sleeping\x07"[..],
      b"\x1b]7501;state=working:id=build\x07",
      b"\x1b]7501;app=nobody\x07",
    ] {
      let events = terminal
        .process(sequence, &mut Vec::new())
        .expect("process malformed report");
      assert!(events.program_status.is_none());
    }
    // Clear is delivered so the Server can drop the record.
    let events = terminal
      .process(b"\x1b]7501;state=clear\x07", &mut Vec::new())
      .expect("process clear");
    assert_eq!(events.program_status.expect("clear").state, "clear");
  }

  #[test]
  fn program_status_reports_split_across_chunks_are_parsed() {
    let mut terminal = TerminalEmulator::new(4, 20);
    let mut sink = Vec::new();
    let first = terminal
      .process(b"\x1b]7501;state=work", &mut sink)
      .expect("first chunk");
    assert!(first.program_status.is_none());
    let second = terminal
      .process(b"ing:app=make\x07", &mut sink)
      .expect("second chunk");
    assert_eq!(second.program_status.expect("report").state, "working");
  }
}
