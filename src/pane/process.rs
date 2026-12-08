use std::{
  io::{
    Read,
    Write,
  },
  path::{
    Path,
    PathBuf,
  },
  sync::{
    Arc,
    Mutex,
    MutexGuard,
    PoisonError,
    atomic::{
      AtomicBool,
      AtomicUsize,
      Ordering,
    },
    mpsc::{
      self,
      Sender,
    },
  },
  thread,
};

use portable_pty::{
  Child,
  CommandBuilder,
  MasterPty,
  PtySize,
  native_pty_system,
};

use crate::{
  events::AppEvent,
  platform::{
    Current,
    SystemInfo,
  },
  shell,
  terminal_emulator::{
    EmulatorEvents,
    TerminalEmulator,
  },
  trace::Trace,
};

const MAX_REPLAY_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const NESTED_CLIENT_ENV: &str = "ZMUX_INSIDE_CLIENT";
/// Maximum characters of Tab text queued for PTY delivery across the whole Server.
/// Sized for agent prompts and pasted text, not just keystrokes.
pub const MAX_PENDING_TEXT_CHARS: usize = 64 * 1024;

type SharedWriter = Arc<Mutex<Box<dyn Write + Send>>>;

/// Server-wide count of characters accepted as Tab text but not yet written to a PTY.
#[derive(Clone, Default)]
pub struct PendingText(Arc<AtomicUsize>);

impl PendingText {
  /// Reserves `characters` when they fit within [`MAX_PENDING_TEXT_CHARS`].
  ///
  /// Only the Server thread reserves; writer threads only release, so a load
  /// followed by an add cannot overshoot the limit.
  fn reserve(&self, characters: usize) -> bool {
    if self.0.load(Ordering::Acquire).saturating_add(characters) > MAX_PENDING_TEXT_CHARS {
      return false;
    }
    self.0.fetch_add(characters, Ordering::AcqRel);
    true
  }

  fn release(&self, characters: usize) { self.0.fetch_sub(characters, Ordering::AcqRel); }
}

pub struct Pane {
  emulator: TerminalEmulator,
  replay: Vec<u8>,
  writer: SharedWriter,
  master: Box<dyn MasterPty + Send>,
  child: Box<dyn Child + Send + Sync>,
  trace: Trace,
  /// Set once queued text can no longer be delivered: the process exited, the Pane was dropped, or a write failed.
  text_closed: Arc<AtomicBool>,
  /// Feeds the text writer thread, started by the first [`Pane::queue_text`].
  text_sender: Option<Sender<Vec<u8>>>,
}

impl Pane {
  #[allow(clippy::too_many_arguments)]
  pub fn shell(
    rows: u16,
    cols: u16,
    tab_id: u64,
    working_directory: &Path,
    shell: &Path,
    environment: &[(std::ffi::OsString, std::ffi::OsString)],
    events: Sender<AppEvent>,
    trace: Trace,
  ) -> Result<Self, Box<dyn std::error::Error>> {
    Self::spawn(
      rows,
      cols,
      tab_id,
      working_directory,
      shell_command_builder(shell, working_directory, environment),
      events,
      trace,
    )
  }

  /// Spawns a Pane running `argv` directly, without a shell. `argv[0]` is
  /// the program; the rest are its arguments. No shell parses the command,
  /// so pipes and redirects need an explicit `sh -c`.
  #[allow(clippy::too_many_arguments)] // Pane constructors mirror each other.
  pub fn command(
    rows: u16,
    cols: u16,
    tab_id: u64,
    working_directory: &Path,
    argv: &[String],
    environment: &[(std::ffi::OsString, std::ffi::OsString)],
    events: Sender<AppEvent>,
    trace: Trace,
  ) -> Result<Self, Box<dyn std::error::Error>> {
    Self::spawn(
      rows,
      cols,
      tab_id,
      working_directory,
      command_builder(argv, working_directory, environment),
      events,
      trace,
    )
  }

  #[allow(clippy::too_many_arguments)]
  fn spawn(
    rows: u16,
    cols: u16,
    tab_id: u64,
    _working_directory: &Path,
    command: portable_pty::CommandBuilder,
    events: Sender<AppEvent>,
    trace: Trace,
  ) -> Result<Self, Box<dyn std::error::Error>> {
    let system = native_pty_system();
    let pair = system.openpty(PtySize {
      rows,
      cols,
      pixel_width: 0,
      pixel_height: 0,
    })?;
    let child = pair.slave.spawn_command(command)?;
    #[cfg(windows)]
    assign_to_kill_on_close_job(&child);
    let mut reader = pair.master.try_clone_reader()?;
    let writer: SharedWriter = Arc::new(Mutex::new(pair.master.take_writer()?));
    let reader_trace = trace.clone();
    thread::Builder::new()
      .name("zmux-pty-reader".to_owned())
      .spawn(move || {
        let mut buffer = [0_u8; 8192];
        loop {
          match reader.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(size) => {
              reader_trace.mark("pty-output-received");
              if events
                .send(AppEvent::PtyOutput {
                  tab_id,
                  bytes: buffer[..size].to_vec(),
                })
                .is_err()
              {
                break;
              }
            }
          }
        }
      })?;

    Ok(Self {
      emulator: TerminalEmulator::new(rows, cols),
      replay: Vec::new(),
      writer,
      master: pair.master,
      child,
      trace,
      text_closed: Arc::new(AtomicBool::new(false)),
      text_sender: None,
    })
  }

  /// Sets whether the PTY emulator advertises OSC 52 forwarding to
  /// applications (XTGETTCAP `Ms` / XTVERSION).
  pub fn set_osc52_advertised(&mut self, advertised: bool) {
    self.emulator.set_osc52_advertised(advertised);
  }

  pub fn process_output(&mut self, bytes: &[u8]) -> std::io::Result<EmulatorEvents> {
    self.replay.extend_from_slice(bytes);
    let events = self
      .emulator
      .process(bytes, &mut **lock_writer(&self.writer))?;
    if self.replay.len() > MAX_REPLAY_BYTES {
      self.replay = self.emulator.snapshot_replay();
      self.replay.truncate(MAX_REPLAY_BYTES);
    }
    lock_writer(&self.writer).flush()?;
    self.trace.mark("pty-output-parsed");
    Ok(events)
  }

  pub fn poll_exit(&mut self) -> std::io::Result<Option<u32>> {
    let status = self.child.try_wait()?.map(|status| status.exit_code());
    if status.is_some() {
      self.text_closed.store(true, Ordering::Release);
    }
    Ok(status)
  }

  pub fn size(&self) -> (u16, u16) { self.emulator.size() }

  /// Returns the Pane's terminal text: scrollback plus visible screen.
  pub fn capture_text(&self, trim: bool, unwrap: bool) -> String {
    self.emulator.capture_text(trim, unwrap)
  }

  pub fn replay(&self) -> &[u8] { &self.replay }

  /// Returns the executable name of the process group currently attached to
  /// this PTY, when the host platform exposes that information.
  ///
  /// The PTY foreground process group identifies the application currently
  /// using the terminal: normally the shell while idle and an interactive
  /// program such as `nvim` while it is running.
  pub fn foreground_process_name(&self) -> Option<String> {
    Current::process_name(self.foreground_pid()?)
  }

  /// Returns the working directory of the PTY's foreground process group, when
  /// the host platform exposes it.
  pub fn foreground_directory(&self) -> Option<PathBuf> {
    Current::process_directory(self.foreground_pid()?)
  }

  /// Process whose name and directory describe this Tab.
  ///
  /// Unix PTYs expose a foreground process group; Windows/ConPTY has no
  /// equivalent, so the shell child process itself stands in (the Windows
  /// `SystemInfo` implementation walks down to its foreground descendant).
  fn foreground_pid(&self) -> Option<u32> {
    #[cfg(not(windows))]
    {
      self.master.process_group_leader().map(|pid| pid as u32)
    }
    #[cfg(windows)]
    {
      self.child.process_id()
    }
  }

  pub fn send(&mut self, bytes: &[u8]) -> std::io::Result<()> {
    lock_writer(&self.writer).write_all(bytes)?;
    self.trace.mark("pty-input-written");
    Ok(())
  }

  /// Queues Tab text for delivery to the PTY without blocking the caller.
  ///
  /// `\n` is sent as `\r` (Enter). A per-Pane writer thread writes queued text in
  /// call order while holding the PTY writer lock, so keystrokes and other text
  /// cannot interleave with it.
  ///
  /// # Errors
  ///
  /// Returns an error when the text would exceed [`MAX_PENDING_TEXT_CHARS`] across
  /// all Panes, or when this Pane can no longer deliver text.
  pub fn queue_text(&mut self, text: &str, pending: &PendingText) -> Result<(), String> {
    if self.text_closed.load(Ordering::Acquire) {
      return Err("Tab can no longer accept text".to_owned());
    }
    let characters = text.chars().count();
    if !pending.reserve(characters) {
      return Err(format!("pending Tab text exceeds {MAX_PENDING_TEXT_CHARS} characters"));
    }
    if self.text_sender.is_none() {
      self.text_sender = Some(
        spawn_text_writer(Arc::clone(&self.writer), pending.clone(), Arc::clone(&self.text_closed))
          .map_err(|error| error.to_string())?,
      );
    }
    let bytes = text.replace('\n', "\r").into_bytes();
    let queued = self
      .text_sender
      .as_ref()
      .is_some_and(|sender| sender.send(bytes).is_ok());
    if !queued {
      pending.release(characters);
      return Err("Tab text writer is unavailable".to_owned());
    }
    Ok(())
  }

  pub fn resize(&mut self, rows: u16, cols: u16) -> std::io::Result<()> {
    self
      .master
      .resize(PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
      })
      .map_err(|error| std::io::Error::other(error.to_string()))?;
    self.emulator.resize(rows, cols);
    Ok(())
  }
}

fn command_builder(
  argv: &[String],
  working_directory: &Path,
  environment: &[(std::ffi::OsString, std::ffi::OsString)],
) -> CommandBuilder {
  let mut command = CommandBuilder::new(&argv[0]);
  for argument in &argv[1..] {
    command.arg(argument);
  }
  for (key, value) in environment {
    command.env(key, value);
  }
  command.env(NESTED_CLIENT_ENV, "1");
  command.cwd(working_directory);
  command
}

/// Encodes named key presses (e.g. `enter`, `ctrl+c`, `shift+left`) into
/// the byte sequence a terminal expects.
///
/// Key names follow the keybinding syntax: modifiers joined with `+`
/// (`ctrl`, `alt`, `shift`, `cmd`/`meta`/`super`), then a key name or a
/// single character. Printable keys are interpreted with a US layout;
/// use text input when exact characters matter on other layouts.
pub fn encode_key_presses(keys: &[String]) -> Result<String, String> {
  let mut encoded = String::new();
  for key in keys {
    encoded.push_str(&encode_key_press(key)?);
  }
  Ok(encoded)
}

fn encode_key_press(key: &str) -> Result<String, String> {
  let unknown = || format!("unknown key: {key}");
  let parts: Vec<&str> = key.split('+').collect();
  let (base, modifiers) = parts.split_last().ok_or_else(unknown)?;
  let mut ctrl = false;
  let mut alt = false;
  let mut shift = false;
  let mut meta = false;
  for modifier in modifiers {
    match modifier.to_ascii_lowercase().as_str() {
      "ctrl" | "control" => ctrl = true,
      "alt" | "option" => alt = true,
      "shift" => shift = true,
      "cmd" | "meta" | "super" => meta = true,
      _ => return Err(unknown()),
    }
  }
  let base = base.to_ascii_lowercase();
  let named: Option<&str> = match base.as_str() {
    "enter" | "return" => Some("\r"),
    "tab" => Some("\t"),
    "backspace" => Some("\u{7f}"),
    "escape" | "esc" => Some("\u{1b}"),
    "space" => Some(" "),
    "delete" | "del" => Some("\u{1b}[3~"),
    "insert" | "ins" => Some("\u{1b}[2~"),
    "home" => Some("\u{1b}[H"),
    "end" => Some("\u{1b}[F"),
    "pageup" | "pgup" => Some("\u{1b}[5~"),
    "pagedown" | "pgdn" => Some("\u{1b}[6~"),
    "up" => Some("\u{1b}[A"),
    "down" => Some("\u{1b}[B"),
    "right" => Some("\u{1b}[C"),
    "left" => Some("\u{1b}[D"),
    "f1" => Some("\u{1b}OP"),
    "f2" => Some("\u{1b}OQ"),
    "f3" => Some("\u{1b}OR"),
    "f4" => Some("\u{1b}OS"),
    "f5" => Some("\u{1b}[15~"),
    "f6" => Some("\u{1b}[17~"),
    "f7" => Some("\u{1b}[18~"),
    "f8" => Some("\u{1b}[19~"),
    "f9" => Some("\u{1b}[20~"),
    "f10" => Some("\u{1b}[21~"),
    "f11" => Some("\u{1b}[23~"),
    "f12" => Some("\u{1b}[24~"),
    _ => None,
  };
  let mut sequence = if let Some(named) = named {
    named.to_owned()
  } else if base.chars().count() == 1 {
    let character = base.chars().next().expect("one character");
    if ctrl {
      let code = match character {
        ' ' => '\0',
        '@' => '\0',
        'a'..='z' => ((character as u8) - b'a' + 1) as char,
        '[' => '\u{1b}',
        '\\' => '\u{1c}',
        ']' => '\u{1d}',
        '^' => '\u{1e}',
        '_' => '\u{1f}',
        '?' => '\u{7f}',
        _ => return Err(unknown()),
      };
      code.to_string()
    } else if shift && character.is_ascii_lowercase() {
      character.to_ascii_uppercase().to_string()
    } else {
      character.to_string()
    }
  } else {
    return Err(unknown());
  };
  if alt && named.is_none() {
    sequence = format!("\u{1b}{sequence}");
  } else if alt {
    // Alt-modified named keys use the CSI 1;3 modifier form where the
    // sequence is a CSI letter; otherwise prefix ESC.
    if sequence.starts_with("\u{1b}[") && sequence.len() == 3 {
      sequence = format!("\u{1b}[1;3{}", &sequence[2..]);
    } else {
      sequence = format!("\u{1b}{sequence}");
    }
  }
  if meta {
    sequence = format!("\u{1b}{sequence}");
  }
  Ok(sequence)
}

fn shell_command_builder(
  shell: &Path,
  working_directory: &Path,
  environment: &[(std::ffi::OsString, std::ffi::OsString)],
) -> CommandBuilder {
  let mut command = CommandBuilder::new(shell);
  for (key, value) in environment {
    command.env(key, value);
  }
  command.env(NESTED_CLIENT_ENV, "1");
  for argument in shell::shell_arguments(shell) {
    command.arg(argument);
  }
  command.cwd(working_directory);
  command
}

/// Assigns the shell child to a Job Object that kills its whole process
/// tree when the last handle closes, so dropping a Pane cannot orphan
/// grandchildren (e.g. `nvim` inside `pwsh`). Best-effort: failure to
/// create or assign the job must never prevent the shell from starting.
#[cfg(windows)]
fn assign_to_kill_on_close_job(child: &Box<dyn Child + Send + Sync>) {
  use windows_sys::Win32::{
    Foundation::HANDLE,
    System::JobObjects::{
      AssignProcessToJobObject,
      CreateJobObjectW,
      JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
      JOBOBJECT_BASIC_LIMIT_INFORMATION,
      JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
      JobObjectExtendedLimitInformation,
      SetInformationJobObject,
    },
  };
  // SAFETY: All pointers are null or point to zeroed, correctly typed
  // structs; the handle comes from the child's own process handle.
  unsafe {
    let Some(raw) = child.as_raw_handle() else {
      return;
    };
    let job: HANDLE = CreateJobObjectW(std::ptr::null(), std::ptr::null());
    if job.is_null() {
      return;
    }
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
      BasicLimitInformation: JOBOBJECT_BASIC_LIMIT_INFORMATION {
        LimitFlags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        ..std::mem::zeroed()
      },
      ..std::mem::zeroed()
    };
    SetInformationJobObject(
      job,
      JobObjectExtendedLimitInformation,
      &raw mut limits as *const _ as *const _,
      std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
    );
    AssignProcessToJobObject(job, raw as HANDLE);
    // The job handle is intentionally leaked: closing it (via
    // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE) when the Pane drops is what
    // terminates the tree. The OS reclaims it with the process.
  }
}

fn lock_writer(writer: &SharedWriter) -> MutexGuard<'_, Box<dyn Write + Send>> {
  writer.lock().unwrap_or_else(PoisonError::into_inner)
}

fn spawn_text_writer(
  writer: SharedWriter,
  pending: PendingText,
  text_closed: Arc<AtomicBool>,
) -> std::io::Result<Sender<Vec<u8>>> {
  let (sender, receiver) = mpsc::channel::<Vec<u8>>();
  thread::Builder::new()
    .name("zmux-pty-text".to_owned())
    .spawn(move || {
      for text in receiver {
        write_text(&writer, &text, &pending, &text_closed);
      }
    })?;
  Ok(sender)
}

/// Writes one queued text while holding the PTY writer lock.
///
/// Releases each character from `pending` as its bytes are accepted. If the PTY
/// stops accepting data, closes the text path and releases the unwritten rest.
fn write_text(writer: &SharedWriter, text: &[u8], pending: &PendingText, text_closed: &AtomicBool) {
  let mut writer = lock_writer(writer);
  let mut written = 0;
  while written < text.len() && !text_closed.load(Ordering::Acquire) {
    match writer.write(&text[written..]) {
      Ok(0) => {
        text_closed.store(true, Ordering::Release);
        break;
      }
      Ok(count) => {
        release_characters(pending, &text[written..written + count]);
        written += count;
      }
      Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
      Err(_) => {
        text_closed.store(true, Ordering::Release);
        break;
      }
    }
  }
  release_characters(pending, &text[written..]);
}

/// Releases one character per leading UTF-8 byte. Continuation bytes are `0b10xxxxxx`.
fn release_characters(pending: &PendingText, bytes: &[u8]) {
  let characters = bytes.iter().filter(|byte| (**byte & 0xC0) != 0x80).count();
  if characters > 0 {
    pending.release(characters);
  }
}

impl Drop for Pane {
  fn drop(&mut self) {
    self.text_closed.store(true, Ordering::Release);
    let _ = self.child.kill();
  }
}

#[cfg(test)]
mod tests {
  use std::{
    ffi::OsStr,
    io::{
      self,
      Write,
    },
    path::Path,
    sync::{
      Arc,
      Mutex,
      atomic::AtomicBool,
    },
  };

  use super::{
    MAX_PENDING_TEXT_CHARS,
    NESTED_CLIENT_ENV,
    PendingText,
    SharedWriter,
    encode_key_presses,
    shell_command_builder,
    write_text,
  };

  #[cfg(not(windows))]
  // Developer approved: do not remove.
  #[test]
  fn shell_command_uses_requested_shell_environment_and_login_mode() {
    let command = shell_command_builder(
      Path::new("/usr/bin/fish"),
      Path::new("/workspace/project"),
      &[(std::ffi::OsString::from("SHELL"), std::ffi::OsString::from("/usr/bin/fish"))],
    );

    assert_eq!(command.get_argv()[0], OsStr::new("/usr/bin/fish"));
    assert_eq!(command.get_argv()[1], OsStr::new("-il"));
    assert_eq!(command.get_env("SHELL"), Some(OsStr::new("/usr/bin/fish")));
    assert_eq!(command.get_env(NESTED_CLIENT_ENV), Some(OsStr::new("1")));
    assert_eq!(
      command.get_cwd().map(|cwd| cwd.as_os_str()),
      Some(Path::new("/workspace/project").as_os_str())
    );
  }

  // Developer approved: do not remove.
  #[test]
  fn shell_command_builder_sets_requested_working_directory() {
    let directory = Path::new("/workspace/project");
    let command = shell_command_builder(Path::new("/bin/sh"), directory, &[(
      std::ffi::OsString::from("SHELL"),
      std::ffi::OsString::from("/bin/sh"),
    )]);

    assert_eq!(command.get_cwd().map(|cwd| cwd.as_os_str()), Some(directory.as_os_str()));
  }

  #[test]
  fn key_presses_encode_named_keys_and_modifiers() {
    let encode = |keys: &[&str]| {
      encode_key_presses(&keys.iter().map(|key| (*key).to_owned()).collect::<Vec<_>>())
    };
    assert_eq!(encode(&["enter"]).unwrap(), "\r");
    assert_eq!(encode(&["ctrl+c"]).unwrap(), "\u{3}");
    assert_eq!(encode(&["ctrl+enter"]).unwrap(), "\r");
    assert_eq!(encode(&["shift+left"]).unwrap(), "\u{1b}[D");
    assert_eq!(encode(&["escape"]).unwrap(), "\u{1b}");
    assert_eq!(encode(&["a", "b"]).unwrap(), "ab");
    assert!(encode(&["bogus-key"]).is_err());
    assert!(encode(&["ctrl+bogus"]).is_err());
  }

  #[test]
  fn pending_text_limit_is_shared_and_released_per_character() {
    let pending = PendingText::default();
    assert!(pending.reserve(MAX_PENDING_TEXT_CHARS));
    assert!(!pending.reserve(1));
    pending.release(1);
    assert!(pending.reserve(1));
  }

  /// Accepts at most two bytes per call, so every multi-byte character is split across writes.
  struct ShortWriter(Arc<Mutex<Vec<u8>>>);

  impl Write for ShortWriter {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
      let count = buffer.len().min(2);
      self
        .0
        .lock()
        .expect("output lock")
        .extend_from_slice(&buffer[..count]);
      Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> { Ok(()) }
  }

  #[test]
  fn partial_writes_deliver_all_bytes_and_release_each_character_once() {
    let output = Arc::new(Mutex::new(Vec::new()));
    let writer: SharedWriter = Arc::new(Mutex::new(Box::new(ShortWriter(Arc::clone(&output)))));
    let pending = PendingText::default();
    let text = "\u{e9}\rx";
    assert!(pending.reserve(text.chars().count()));

    write_text(&writer, text.as_bytes(), &pending, &AtomicBool::new(false));

    assert_eq!(*output.lock().expect("output lock"), text.as_bytes());
    assert!(pending.reserve(MAX_PENDING_TEXT_CHARS));
  }

  #[test]
  fn closed_text_path_discards_queued_text_and_releases_it() {
    let output = Arc::new(Mutex::new(Vec::new()));
    let writer: SharedWriter = Arc::new(Mutex::new(Box::new(ShortWriter(Arc::clone(&output)))));
    let pending = PendingText::default();
    assert!(pending.reserve(3));

    write_text(&writer, b"abc", &pending, &AtomicBool::new(true));

    assert!(output.lock().expect("output lock").is_empty());
    assert!(pending.reserve(MAX_PENDING_TEXT_CHARS));
  }
}
