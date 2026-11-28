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

#[derive(Default)]
pub struct EmulatorEvents {
  pub title: Option<String>,
  pub clipboard_stores: Vec<String>,
  pub clipboard_loads: Vec<ClipboardFormatter>,
}

pub struct TerminalEmulator {
  term: Term<EventProxy>,
  parser: Processor,
  events: EventProxy,
  title: Option<String>,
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
    }
  }

  pub fn process(
    &mut self,
    bytes: &[u8],
    writer: &mut dyn Write,
  ) -> std::io::Result<EmulatorEvents> {
    self.parser.advance(&mut self.term, bytes);
    let mut events = EmulatorEvents::default();
    for event in self.events.events.borrow_mut().drain(..) {
      match event {
        Event::PtyWrite(text) => writer.write_all(text.as_bytes())?,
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
        Event::ClipboardLoad(_, format) => events.clipboard_loads.push(format),
        Event::ColorRequest(_, _)
        | Event::MouseCursorDirty
        | Event::CursorBlinkingChange
        | Event::Wakeup
        | Event::Bell
        | Event::Exit
        | Event::ChildExit(_) => {}
      }
    }
    Ok(events)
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
}
