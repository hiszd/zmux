//! Client-side session orchestration and event loop.
//!
//! This module owns the boundary between the server connection, terminal input,
//! application state, Lua callbacks, and ratatui rendering. [`run`] performs
//! startup and cleanup; [`run_event_loop`] then follows the main cycle:
//!
//! ```text
//! receive input/server event
//!     -> mutate ClientSession and produce Effects
//!     -> dispatch Lua events and runtime commands
//!     -> redraw when Effects::redraw is set
//! ```
//!
//! In simplified form, the ownership of the loop looks like this:
//!
//! ```ignore
//! loop {
//!     if needs_draw {
//!         build_ui_render(&session, &config);
//!         terminal.draw(|frame| ui::draw(frame, &view))?;
//!         needs_draw = false;
//!     }
//!
//!     let event = receiver.recv_timeout(next_timeout)?;
//!     let effects = handle_event(event, &mut context)?;
//!     dispatch_ui_events(effects, &mut context)?;
//! }
//! ```
//!
//! Rendering is deliberately demand-driven. The loop waits on the event
//! channel when no redraw is needed, but periodically wakes to expire key
//! sequences and temporary warnings. Terminal output only requests a redraw
//! when it belongs to the active tab.

use std::{
  collections::{
    HashMap,
    HashSet,
    VecDeque,
  },
  io,
  path::{
    Path,
    PathBuf,
  },
  sync::{
    Arc,
    atomic::{
      AtomicBool,
      Ordering,
    },
    mpsc::{
      self,
      Receiver,
      RecvTimeoutError,
      Sender,
    },
  },
  thread,
  time::{
    Duration,
    Instant,
  },
};

use crossterm::{
  cursor::{
    SetCursorStyle,
    Show,
  },
  event::{
    self,
    DisableBracketedPaste,
    EnableBracketedPaste,
    Event,
    KeyCode,
    KeyEventKind,
    KeyboardEnhancementFlags,
    PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
  },
  execute,
  terminal::{
    EnterAlternateScreen,
    LeaveAlternateScreen,
    disable_raw_mode,
    enable_raw_mode,
  },
};
use interprocess::local_socket::prelude::*;
use ratatui::{
  Terminal,
  backend::CrosstermBackend,
  layout::Rect,
};
use zmux::{
  protocol::{
    AdminRequest,
    AdminResponse,
    ClientHello,
    ClientMessage,
    ClientRequest,
    ServerMessage,
    SessionSnapshot,
    SessionSummary,
    TabSnapshot as WireTab,
    TerminalSnapshot,
    Viewport,
    read_frame,
    write_frame,
  },
  transport::{
    self,
    Endpoint,
  },
};

use super::config_reload::ConfigReloader;
use crate::{
  clipboard::{
    ClipboardProvider,
    SystemClipboard,
  },
  input::{
    KeyDispatcher,
    KeyOutcome,
    KeyTimeout,
    key_notation::{
      self,
      KeyStroke,
    },
    which_key::WhichKeyPopup,
  },
  lua::{
    self,
    AppEvent as UiEvent,
    AppSnapshot,
    LuaConfig,
    RuntimeCommand,
    TabSnapshot,
  },
  terminal_emulator::TerminalEmulator,
  trace::Trace,
  ui,
};

/// Safety bound preventing Lua callbacks from creating an unbounded event loop.
const MAX_CALLBACK_COMMANDS: usize = 128;
const SHUTDOWN_DELAY: Duration = Duration::from_millis(200);

/// Starts the interactive client for a session.
///
/// This function initializes the interactive terminal, runs awaited PreAttach
/// work, connects to the server, starts the reader/writer/input worker threads,
/// and hands control to [`run_event_loop`]. Terminal mode is restored on every
/// return path through [`TerminalModeGuard`] and the final cursor cleanup.
///
/// The CLI preflight has already created or resolved the server-side Session.
/// This function runs PreAttach in an initialized TUI, then attaches the Client
/// to the resolved Session. Errors from connection, terminal setup, or the event
/// loop are propagated to the caller.
pub fn run(
  endpoint: Endpoint,
  created_session: bool,
  mut startup_commands: Vec<RuntimeCommand>,
  config: lua::AppConfig,
  config_path: Option<PathBuf>,
  config_arguments: Vec<String>,
) -> Result<(), Box<dyn std::error::Error>> {
  let trace = Trace::from_environment();
  trace.mark("client-start");
  let size = crossterm::terminal::size().inspect_err(|error| {
    trace.error("client.terminal_size", error);
  })?;
  let options = traced_lua(&trace, "lua.sync_options initial", config.lua.sync_options())?;
  let pane_size = ui::pane_size(size.0, size.1, &options);
  let viewport = Viewport {
    rows: pane_size.0.max(1),
    columns: pane_size.1.max(1),
  };
  let terminal_mode = TerminalModeGuard::enter(config.cursor_shape).inspect_err(|error| {
    trace.error("client.terminal_mode", error);
  })?;
  let backend = CrosstermBackend::new(io::stdout());
  let mut terminal = Terminal::new(backend)?;
  let prepared_session = config.lua.launch_state()?.session_name;
  let (launch, pre_attach_commands) = run_pre_attach_ui(&endpoint, &mut terminal, &config)?;
  let created_session = created_session && prepared_session == launch.session_name;
  startup_commands.extend(pre_attach_commands);
  if launch.require_session && launch.session_name.is_none() {
    println!("no active sessions");
    terminal.show_cursor()?;
    drop(terminal);
    drop(terminal_mode);
    return Ok(());
  }

  let connection = connect(
    &endpoint,
    launch.session_name.clone(),
    launch.create_if_missing,
    launch.fail_if_exists,
    launch.working_directory.clone(),
    viewport,
    config.default_shell.as_deref(),
  )
  .inspect_err(|error| {
    trace.error("client.connect", error.as_ref());
  })?;
  let (reader, writer) = connection.stream.split();
  let (event_sender, receiver) = mpsc::channel();
  spawn_server_reader(reader, event_sender.clone())?;
  let request_sender = spawn_server_writer(writer, event_sender.clone())?;
  let input_stop = Arc::new(AtomicBool::new(false));
  let input_thread = spawn_input_reader(event_sender, input_stop.clone(), trace.clone())?;
  let result = run_event_loop(
    &mut terminal,
    config,
    config_path,
    config_arguments,
    launch.clone(),
    receiver,
    request_sender,
    ClientSession::new(connection.session, connection.terminals, viewport),
    connection.client_id,
    ClientStartup {
      created_session,
      commands: startup_commands,
    },
    trace.clone(),
  );

  if let Err(error) = &result {
    trace.error("client.event_loop", error.as_ref());
  }
  trace.mark(&format!(
    "shutdown-event-loop-returned outcome={}",
    if result.is_ok() { "ok" } else { "error" }
  ));
  thread::sleep(SHUTDOWN_DELAY);
  trace.mark("shutdown-delay-complete");
  input_stop.store(true, Ordering::Relaxed);
  let _ = input_thread.join();
  trace.mark("shutdown-input-reader-joined");
  let drained = drain_pending_input(&trace)?;
  trace.mark(&format!("shutdown-pending-input-drained count={drained}"));

  terminal.show_cursor()?;
  drop(terminal);
  drop(terminal_mode);
  result
}

fn list_sessions(endpoint: &Endpoint) -> Result<Vec<SessionSummary>, Box<dyn std::error::Error>> {
  let Ok(mut stream) = transport::connect(endpoint) else {
    return Ok(Vec::new());
  };
  write_frame(&mut stream, &ClientMessage::Admin(AdminRequest::ListSessions))?;
  let ServerMessage::AdminResult { result } = read_frame(&mut stream)? else {
    return Err("server returned an unexpected session-list response".into());
  };
  let AdminResponse::Sessions(sessions) = result? else {
    return Err("server returned an unexpected administrative response".into());
  };
  Ok(sessions)
}

fn run_pre_attach_ui(
  endpoint: &Endpoint,
  terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
  config: &lua::AppConfig,
) -> Result<(lua::LaunchState, Vec<RuntimeCommand>), Box<dyn std::error::Error>> {
  let mut deferred = Vec::new();
  let mut dispatcher =
    KeyDispatcher::new(config.prefix_key, config.sequence_timeout, config.keymap.clone());
  let mut needs_session_picker = false;
  draw_pre_attach_ui(terminal, config)?;

  for handler in config.lua.event_handlers("PreAttach") {
    let commands = config.lua.invoke_event_handler(&handler, &UiEvent {
      name: "PreAttach".to_owned(),
      ..UiEvent::default()
    })?;
    for command in commands {
      match command {
        RuntimeCommand::OpenSessionPicker if handler.await_completion => {
          needs_session_picker = true;
        }
        RuntimeCommand::PreAttachServer(request) => {
          run_pre_attach_server_request(endpoint, config, request)?;
        }
        RuntimeCommand::Redraw => {}
        command => deferred.push(command),
      }
    }
    if handler.await_completion && config.lua.focused_ui_captures_input() {
      run_pre_attach_input_until(
        endpoint,
        terminal,
        config,
        &mut dispatcher,
        &mut deferred,
        || !config.lua.focused_ui_captures_input(),
      )?;
    }
    if needs_session_picker {
      pick_session_before_attach(endpoint, terminal, config, &mut dispatcher, &mut deferred)?;
      needs_session_picker = false;
    }
  }

  let mut launch = config.lua.launch_state()?;
  if launch.require_session && launch.session_name.is_none() {
    pick_session_before_attach(endpoint, terminal, config, &mut dispatcher, &mut deferred)?;
    launch = config.lua.launch_state()?;
  }
  Ok((launch, deferred))
}

fn pick_session_before_attach(
  endpoint: &Endpoint,
  terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
  config: &lua::AppConfig,
  dispatcher: &mut KeyDispatcher,
  deferred: &mut Vec<RuntimeCommand>,
) -> Result<(), Box<dyn std::error::Error>> {
  let sessions = list_sessions(endpoint)?;
  let names: Vec<_> = sessions
    .iter()
    .map(|session| session.number.clone())
    .collect();
  if names.is_empty() {
    return Ok(());
  }
  let (completion, commands) = config.lua.start_string_picker(&names)?;
  process_pre_attach_commands(endpoint, config, commands, deferred)?;
  run_pre_attach_input_until(endpoint, terminal, config, dispatcher, deferred, || {
    completion.is_complete()
  })?;
  if let Some(session) = completion.selected() {
    config.lua.set_launch_session(Some(&session))?;
  }
  Ok(())
}

fn draw_pre_attach_ui(
  terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
  config: &lua::AppConfig,
) -> Result<(), Box<dyn std::error::Error>> {
  let options = config.lua.sync_options()?;
  terminal.draw(|frame| {
    let area = frame.area();
    let top_height = options.top_bars.min(area.height);
    let bottom_height = options
      .bottom_bars
      .min(area.height.saturating_sub(top_height));
    let panel = Rect::new(
      area.x,
      area.y.saturating_add(top_height),
      area.width,
      area
        .height
        .saturating_sub(top_height)
        .saturating_sub(bottom_height),
    );
    let top = Rect::new(area.x, area.y, area.width, top_height);
    let bottom = Rect::new(
      area.x,
      area
        .y
        .saturating_add(area.height.saturating_sub(bottom_height)),
      area.width,
      bottom_height,
    );
    frame.render_widget(ratatui::widgets::Clear, area);
    config.lua.render_ui_bars(top, bottom, frame.buffer_mut());
    config.lua.render_ui_elements(panel, frame.buffer_mut());
  })?;
  Ok(())
}

fn run_pre_attach_input_until(
  endpoint: &Endpoint,
  terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
  config: &lua::AppConfig,
  dispatcher: &mut KeyDispatcher,
  deferred: &mut Vec<RuntimeCommand>,
  mut done: impl FnMut() -> bool,
) -> Result<(), Box<dyn std::error::Error>> {
  while !done() {
    draw_pre_attach_ui(terminal, config)?;
    match event::read()? {
      Event::Key(key) if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) => {
        let leader_input = dispatcher.is_leader() || dispatcher.is_prefix_key(key);
        if !leader_input {
          let stroke = KeyStroke::from_crossterm(key);
          let binding = stroke.and_then(|stroke| {
            config
              .lua
              .focused_ui_binding(stroke)
              .or_else(|| config.lua.focused_ui_on_key())
          });
          if let Some((_, callback, handle)) = binding {
            let commands = config.lua.invoke_ui_key_callback(&callback, handle, key)?;
            process_pre_attach_commands(endpoint, config, commands, deferred)?;
            continue;
          }
          if config.lua.focused_ui_captures_input() {
            if key.code == KeyCode::Esc && config.lua.dismiss_focused_ui() {
              continue;
            }
            continue;
          }
        }
        if let KeyOutcome::Execute(callback) = dispatcher.handle_event(key, Instant::now()) {
          let commands = config.lua.invoke_key_callback(&callback)?;
          process_pre_attach_commands(endpoint, config, commands, deferred)?;
        }
      }
      Event::Paste(text) => {
        if dispatcher.is_leader() {
          continue;
        }
        if let Some((_, callback, handle)) = config.lua.focused_ui_on_paste() {
          let commands = config
            .lua
            .invoke_ui_paste_callback(&callback, handle, &text)?;
          process_pre_attach_commands(endpoint, config, commands, deferred)?;
        }
      }
      Event::Resize(_, _) => {}
      _ => {}
    }
  }
  Ok(())
}

fn process_pre_attach_commands(
  endpoint: &Endpoint,
  config: &lua::AppConfig,
  commands: Vec<RuntimeCommand>,
  deferred: &mut Vec<RuntimeCommand>,
) -> Result<(), Box<dyn std::error::Error>> {
  for command in commands {
    match command {
      RuntimeCommand::PreAttachServer(request) => {
        run_pre_attach_server_request(endpoint, config, request)?;
      }
      RuntimeCommand::Redraw => {}
      command => deferred.push(command),
    }
  }
  Ok(())
}

fn run_pre_attach_server_request(
  endpoint: &Endpoint,
  config: &lua::AppConfig,
  request: zmux::protocol::HeadlessRequest,
) -> Result<(), Box<dyn std::error::Error>> {
  let launch = config.lua.launch_state()?;
  let updated_session = match &request {
    zmux::protocol::HeadlessRequest::SessionRename { id: Some(id), name }
      if launch.session_name.as_deref() == Some(id.as_str()) =>
    {
      Some(Some(name.clone()))
    }
    zmux::protocol::HeadlessRequest::SessionRemove { id: Some(id) }
      if launch.session_name.as_deref() == Some(id.as_str()) =>
    {
      Some(None)
    }
    _ => None,
  };
  let mut stream = transport::connect(endpoint)?;
  write_frame(
    &mut stream,
    &ClientMessage::HeadlessHello(zmux::protocol::HeadlessHello {
      protocol_version: zmux::protocol::PROTOCOL_VERSION,
      working_directory: launch.working_directory,
      shell: current_shell(config.default_shell.as_deref()),
      environment: std::env::vars().collect(),
    }),
  )?;
  write_frame(&mut stream, &ClientMessage::HeadlessRequest { id: 1, request })?;
  match read_frame::<_, ServerMessage>(&mut stream)? {
    ServerMessage::HeadlessReply {
      id: 1,
      result: Ok(zmux::protocol::HeadlessResult::Accepted),
    } => {
      if let Some(session) = updated_session {
        config.lua.set_launch_session(session.as_deref())?;
      }
      Ok(())
    }
    ServerMessage::HeadlessReply {
      id: 1,
      result: Err(error),
    } => Err(error.into()),
    other => Err(format!("unexpected PreAttach Server response: {other:?}").into()),
  }
}

/// RAII guard for raw mode, the alternate screen, cursor shape, and enhanced
/// keyboard reporting.
///
/// Keeping terminal setup and teardown together is important: dropping this
/// guard restores the user's shell even when the event loop returns an error.
struct TerminalModeGuard;

impl TerminalModeGuard {
  /// Enters the terminal mode required by the interactive client.
  fn enter(cursor_shape: ui::CursorShape) -> io::Result<Self> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    if let Err(error) = execute!(
      stdout,
      EnterAlternateScreen,
      EnableBracketedPaste,
      cursor_shape.terminal_style(),
      PushKeyboardEnhancementFlags(
        KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
          | KeyboardEnhancementFlags::REPORT_EVENT_TYPES
          | KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES,
      )
    ) {
      let _ = disable_raw_mode();
      return Err(error);
    }
    Ok(Self)
  }
}

impl Drop for TerminalModeGuard {
  fn drop(&mut self) {
    let mut stdout = io::stdout();
    let _ = execute!(
      stdout,
      PopKeyboardEnhancementFlags,
      DisableBracketedPaste,
      SetCursorStyle::DefaultUserShape,
      LeaveAlternateScreen,
      Show
    );
    let _ = disable_raw_mode();
  }
}

/// State returned by the server handshake.
struct InitialConnection {
  /// Connected stream retained for splitting into reader and writer halves.
  stream: interprocess::local_socket::prelude::LocalSocketStream,
  /// Client identity assigned by the server.
  client_id: u64,
  /// Initial session snapshot.
  session: SessionSnapshot,
  /// Initial terminal snapshots for the session's tabs.
  terminals: Vec<TerminalSnapshot>,
}

/// Connects to the server and completes the client handshake.
///
/// The client sends its protocol version, optional session target, working
/// directory, and PTY viewport. It then waits for both acceptance and the
/// initial session state before returning.
fn current_shell(configured_shell: Option<&Path>) -> PathBuf {
  if let Some(shell) = configured_shell {
    return shell.to_owned();
  }
  #[cfg(windows)]
  {
    std::env::var_os("COMSPEC")
      .map(PathBuf::from)
      .unwrap_or_else(|| PathBuf::from("cmd.exe"))
  }
  #[cfg(not(windows))]
  {
    std::env::var_os("SHELL")
      .map(PathBuf::from)
      .unwrap_or_else(|| PathBuf::from("sh"))
  }
}

fn connect(
  endpoint: &Endpoint,
  session_name: Option<String>,
  create_if_missing: bool,
  fail_if_exists: bool,
  working_directory: PathBuf,
  viewport: Viewport,
  configured_shell: Option<&Path>,
) -> Result<InitialConnection, Box<dyn std::error::Error>> {
  let mut stream = transport::connect(endpoint)?;
  write_frame(
    &mut stream,
    &ClientMessage::Hello(ClientHello {
      protocol_version: zmux::protocol::PROTOCOL_VERSION,
      session_name,
      create_if_missing,
      fail_if_exists,
      shell: current_shell(configured_shell),
      environment: std::env::vars().collect(),
      working_directory,
      viewport,
    }),
  )?;
  let mut client_id = None;
  loop {
    match read_frame::<_, ServerMessage>(&mut stream)? {
      ServerMessage::HelloAccepted { client_id: id, .. } => client_id = Some(id),
      ServerMessage::HelloRejected { reason } => return Err(reason.into()),
      ServerMessage::InitialState { session, terminals } => {
        let client_id = client_id.ok_or("server sent state before accepting the Client")?;
        return Ok(InitialConnection {
          stream,
          client_id,
          session,
          terminals,
        });
      }
      message => {
        return Err(format!("unexpected handshake message: {message:?}").into());
      }
    }
  }
}

/// Client-side terminal state for one tab.
///
/// The emulator owns the current terminal grid used by [`ui::draw`]. The title is
/// copied separately because terminal output may update it incrementally.
struct TerminalView {
  /// Alacritty terminal emulator and screen buffer.
  emulator: TerminalEmulator,
  /// Most recently observed terminal title.
  title: String,
  /// Process exit status, if the process has exited.
  exit_code: Option<u32>,
}

impl TerminalView {
  /// Builds a parser and replays the server's terminal snapshot into it.
  fn from_snapshot(snapshot: TerminalSnapshot) -> Self {
    let mut emulator = TerminalEmulator::new(snapshot.rows, snapshot.columns);
    let _ = emulator.process(&snapshot.bytes, &mut io::sink());
    let fallback_title = format!("Terminal {}", snapshot.tab_id);
    let title = if snapshot.title.is_empty() {
      fallback_title.clone()
    } else {
      snapshot.title
    };
    Self {
      emulator,
      title,
      exit_code: snapshot.exit_code,
    }
  }
}

/// Whether a workspace dialog creates a workspace or edits an existing one.
#[derive(Clone, Copy)]
enum WorkspaceDialogMode {
  /// Create a new workspace.
  Create,
  /// Edit the workspace with this stable ID.
  Edit(u64),
}

/// Field currently focused in the workspace form.
#[derive(Clone, Copy, PartialEq, Eq)]
enum WorkspaceField {
  /// Working-directory field.
  Directory,
  /// Optional workspace-name field.
  Name,
}

/// Mutable state for the create/edit workspace form.
struct WorkspaceDialog {
  /// Whether submission creates or edits.
  mode: WorkspaceDialogMode,
  /// Directory selected for the workspace.
  working_directory: PathBuf,
  /// Optional explicit workspace name.
  name: String,
  /// Form field currently selected for editing.
  field: WorkspaceField,
  /// Whether the selected field is accepting text input.
  editing: bool,
}

/// One row in the working-directory picker.
struct DirectoryEntry {
  /// Display text used by fuzzy filtering and the modal.
  label: String,
  /// Directory navigated to or selected.
  path: PathBuf,
  /// Whether Enter selects this directory instead of opening it.
  use_current: bool,
}

/// Navigable, fuzzy-filtered directory picker nested inside a workspace form.
struct DirectoryPicker {
  /// Form restored when the picker closes.
  form: WorkspaceDialog,
  /// Directory whose children are currently listed.
  directory: PathBuf,
  /// Current fuzzy-search query.
  query: String,
  /// Entries in the unfiltered list.
  entries: Vec<DirectoryEntry>,
  /// Index within the filtered results.
  highlighted: usize,
}

/// Active workspace-related modal.
enum WorkspaceModal {
  /// Create/edit form.
  Form(WorkspaceDialog),
  /// Directory selection view opened from the form.
  Directory(DirectoryPicker),
}

/// Owned, render-ready representation of any client modal.
struct ModalDisplay {
  /// Border title.
  title: String,
  /// Optional filter query.
  query: Option<String>,
  /// Rows displayed by the modal renderer.
  rows: Vec<String>,
  /// Selected row in display coordinates.
  selected_row: Option<usize>,
  /// Keyboard help or status footer.
  footer: String,
}

/// All client-owned state needed to process events and build a UI frame.
///
/// The server remains authoritative for session/workspace/tab structure;
/// terminal parsers, modal state, warnings, and redraw flags are local client
/// concerns.
struct ClientSession {
  snapshot: SessionSnapshot,
  terminals: HashMap<u64, TerminalView>,
  viewport: Viewport,
  last_error: Option<String>,
  key_warning: Option<(String, Instant)>,
  workspace_modal: Option<WorkspaceModal>,
  which_key_scroll: usize,
  which_key_options: crate::lua::WhichKeyOptions,
  pending_shutdown: Option<(KeyCode, Vec<RuntimeCommand>)>,
}

impl ClientSession {
  /// Creates client state from the server's initial snapshot.
  fn new(snapshot: SessionSnapshot, terminals: Vec<TerminalSnapshot>, viewport: Viewport) -> Self {
    Self {
      snapshot,
      terminals: terminals
        .into_iter()
        .map(|terminal| {
          let id = terminal.tab_id;
          (id, TerminalView::from_snapshot(terminal))
        })
        .collect(),
      viewport,
      last_error: None,
      key_warning: None,
      workspace_modal: None,
      which_key_scroll: 0,
      which_key_options: crate::lua::WhichKeyOptions::default(),
      pending_shutdown: None,
    }
  }

  /// Returns the workspace selected by the session snapshot.
  fn active_workspace(&self) -> Option<&zmux::protocol::WorkspaceSnapshot> {
    self
      .snapshot
      .workspaces
      .iter()
      .find(|workspace| workspace.id == self.snapshot.active_workspace_id)
  }

  /// Returns the active tab within the active workspace.
  fn active_tab(&self) -> Option<&WireTab> {
    let workspace = self.active_workspace()?;
    workspace
      .tabs
      .iter()
      .find(|tab| tab.id == workspace.active_tab_id)
  }

  /// Returns the parsed terminal belonging to the active tab.
  fn active_terminal(&self) -> Option<&TerminalView> { self.terminals.get(&self.active_tab()?.id) }

  /// Encodes pasted text using the active terminal's bracketed-paste mode.
  fn encode_paste(&self, text: &str) -> Vec<u8> {
    self
      .active_terminal()
      .map_or_else(|| text.as_bytes().to_vec(), |terminal| terminal.emulator.encode_paste(text))
  }

  /// Updates server state and applies any terminal snapshots included with it.
  fn set_snapshot(&mut self, snapshot: SessionSnapshot, terminals: Vec<TerminalSnapshot>) {
    let live_tabs: HashSet<_> = snapshot
      .workspaces
      .iter()
      .flat_map(|workspace| &workspace.tabs)
      .map(|tab| tab.id)
      .collect();
    self
      .terminals
      .retain(|tab_id, _| live_tabs.contains(tab_id));
    for terminal in terminals {
      let id = terminal.tab_id;
      self
        .terminals
        .insert(id, TerminalView::from_snapshot(terminal));
    }
    self.snapshot = snapshot;
  }

  /// Updates the error shown in the status Bar and reports whether it changed.
  fn set_last_error(&mut self, error: Option<String>) -> bool {
    if self.last_error == error {
      return false;
    }
    self.last_error = error;
    true
  }

  /// Feeds terminal output into a tab's Alacritty emulator.
  fn process_output(&mut self, tab_id: u64, bytes: &[u8]) -> Vec<Vec<u8>> {
    let Some(terminal) = self.terminals.get_mut(&tab_id) else {
      return Vec::new();
    };
    let events = match terminal.emulator.process(bytes, &mut io::sink()) {
      Ok(events) => events,
      Err(_) => return Vec::new(),
    };
    let clipboard = SystemClipboard;
    events
      .clipboard_loads
      .into_iter()
      .filter_map(|format| clipboard.read().ok().map(|text| format(&text).into_bytes()))
      .collect()
  }

  /// Builds the public application snapshot exposed to Lua callbacks.
  ///
  /// Tab indices are one-based for configuration-facing APIs, while the
  /// internal active-tab index remains zero-based.
  fn snapshot_for_lua(
    &self,
    leader_mode: bool,
    terminal_width: u16,
    terminal_height: u16,
  ) -> AppSnapshot {
    let tabs: Vec<TabSnapshot> = self
      .active_workspace()
      .into_iter()
      .flat_map(|workspace| workspace.tabs.iter().enumerate())
      .map(|(index, tab)| {
        let exit_code = self.terminals.get(&tab.id).and_then(|view| view.exit_code);
        TabSnapshot {
          id: tab.id,
          name: tab.name.clone(),
          index: index + 1,
          title: self
            .terminals
            .get(&tab.id)
            .map_or_else(|| tab.title.clone(), |view| view.title.clone()),
          selected: self.active_tab().is_some_and(|active| active.id == tab.id),
          exit_code,
        }
      })
      .collect();
    AppSnapshot {
      session: Some(self.snapshot.clone()),
      last_error: self.last_error.clone(),
      tabs,
      active_tab: self.active_workspace().and_then(|workspace| {
        workspace
          .tabs
          .iter()
          .position(|tab| tab.id == workspace.active_tab_id)
      }),
      leader_mode,
      terminal_rows: terminal_height,
      terminal_columns: terminal_width,
    }
  }

  /// Stores the viewport most recently sent to the server.
  fn resize(&mut self, viewport: Viewport) { self.viewport = viewport; }

  /// Opens a create-workspace form seeded from the active directory.
  fn open_create_workspace(&mut self) -> Result<(), Box<dyn std::error::Error>> {
    let working_directory = self
      .active_workspace()
      .map(|workspace| workspace.working_directory.clone())
      .map_or_else(std::env::current_dir, Ok)?;
    self.workspace_modal = Some(WorkspaceModal::Form(WorkspaceDialog {
      mode: WorkspaceDialogMode::Create,
      working_directory,
      name: String::new(),
      field: WorkspaceField::Directory,
      editing: false,
    }));
    Ok(())
  }

  /// Opens an edit-workspace form for the active workspace.
  fn open_edit_workspace(&mut self) -> Result<(), Box<dyn std::error::Error>> {
    let workspace = self
      .active_workspace()
      .ok_or("Session has no active Workspace")?;
    self.workspace_modal = Some(WorkspaceModal::Form(WorkspaceDialog {
      mode: WorkspaceDialogMode::Edit(workspace.id),
      working_directory: workspace.working_directory.clone(),
      name: workspace.explicit_name.clone().unwrap_or_default(),
      field: WorkspaceField::Directory,
      editing: false,
    }));
    Ok(())
  }

  /// Converts the active workspace modal into render data.
  fn modal_display(&self) -> Option<ModalDisplay> {
    match self.workspace_modal.as_ref()? {
      WorkspaceModal::Form(form) => {
        let directory_name = form
          .working_directory
          .file_name()
          .map(|name| name.to_string_lossy().into_owned())
          .unwrap_or_else(|| form.working_directory.to_string_lossy().into_owned());
        let name = if form.name.is_empty() {
          format!("(automatic: {directory_name})")
        } else {
          form.name.clone()
        };
        let title = match form.mode {
          WorkspaceDialogMode::Create => "Create Workspace",
          WorkspaceDialogMode::Edit(_) => "Edit Workspace",
        };
        Some(ModalDisplay {
          title: title.to_owned(),
          query: None,
          rows: vec![
            format!("Directory: {}", form.working_directory.display()),
            format!("Name (optional): {name}"),
          ],
          selected_row: Some(match form.field {
            WorkspaceField::Directory => 0,
            WorkspaceField::Name => 1,
          }),
          footer: "Tab: next  Shift+Tab: previous  e: edit  Enter: submit  Esc: cancel".to_owned(),
        })
      }
      WorkspaceModal::Directory(picker) => {
        let visible = picker.visible_indices();
        Some(ModalDisplay {
          title: "Choose Working Directory".to_owned(),
          query: Some(picker.query.clone()),
          rows: visible
            .iter()
            .map(|index| picker.entries[*index].label.clone())
            .collect(),
          selected_row: (!visible.is_empty()).then_some(picker.highlighted),
          footer: "Arrows: move  Enter: open/use  Esc: back".to_owned(),
        })
      }
    }
  }
}

impl DirectoryPicker {
  /// Opens a picker for the form's current directory and loads its entries.
  fn new(form: WorkspaceDialog) -> io::Result<Self> {
    let directory = form.working_directory.clone();
    let mut picker = Self {
      form,
      directory,
      query: String::new(),
      entries: Vec::new(),
      highlighted: 0,
    };
    picker.reload()?;
    Ok(picker)
  }

  /// Rebuilds the current-directory, parent, and child-directory entries.
  ///
  /// Children are sorted case-insensitively and the highlight is reset to the
  /// first result after navigation.
  fn reload(&mut self) -> io::Result<()> {
    let mut entries = vec![DirectoryEntry {
      label: format!("Use this directory: {}", self.directory.display()),
      path: self.directory.clone(),
      use_current: true,
    }];
    if let Some(parent) = self.directory.parent()
      && parent != self.directory
    {
      entries.push(DirectoryEntry {
        label: "../".to_owned(),
        path: parent.to_path_buf(),
        use_current: false,
      });
    }
    let mut children = Vec::new();
    for entry in std::fs::read_dir(&self.directory)? {
      let entry = entry?;
      if entry.file_type()?.is_dir() {
        let label = entry.file_name().to_string_lossy().into_owned();
        children.push(DirectoryEntry {
          label,
          path: entry.path(),
          use_current: false,
        });
      }
    }
    children.sort_by_key(|entry| entry.label.to_lowercase());
    entries.extend(children);
    self.entries = entries;
    self.highlighted = 0;
    Ok(())
  }

  /// Returns source entry indices matching the current query.
  fn visible_indices(&self) -> Vec<usize> {
    let labels = self
      .entries
      .iter()
      .map(|entry| entry.label.clone())
      .collect::<Vec<_>>();
    zmux::picker::fuzzy_filter(&self.query, &labels)
  }

  /// Moves the filtered-result highlight, wrapping at either end.
  fn move_highlight(&mut self, direction: i32) {
    let count = self.visible_indices().len();
    if count == 0 {
      self.highlighted = 0;
    } else if direction < 0 {
      self.highlighted = if self.highlighted == 0 {
        count - 1
      } else {
        self.highlighted - 1
      };
    } else {
      self.highlighted = (self.highlighted + 1) % count;
    }
  }

  /// Confirms the highlighted entry.
  ///
  /// Selecting “use this directory” returns a path. Selecting another entry
  /// navigates into it, reloads the picker, and returns `None`.
  fn confirm(&mut self) -> io::Result<Option<PathBuf>> {
    let visible = self.visible_indices();
    let Some(entry_index) = visible.get(self.highlighted).copied() else {
      return Ok(None);
    };
    let entry = &self.entries[entry_index];
    if entry.use_current {
      Ok(Some(entry.path.clone()))
    } else {
      self.directory = entry.path.clone();
      self.query.clear();
      self.reload()?;
      Ok(None)
    }
  }
}

/// Accumulated consequences of handling one input or server event.
///
/// Effects separate state transitions from the event loop: handlers can ask
/// for a redraw, queue Lua events, or terminate without directly controlling
/// the loop.
#[derive(Default)]
struct Effects {
  /// Stop the client loop.
  quit: bool,
  /// Request another ratatui frame.
  redraw: bool,
  /// Application events to deliver to Lua handlers.
  events: Vec<UiEvent>,
  /// Runtime commands waiting to be applied.
  commands: Vec<RuntimeCommand>,
  /// Server request IDs that must complete before the startup screen is shown.
  awaited_requests: Vec<u64>,
  /// Terminal responses that must be forwarded to the server PTY.
  inputs: Vec<(u64, Vec<u8>)>,
}

impl Effects {
  /// Combines flags and appends pending events in their existing order.
  fn merge(&mut self, mut other: Self) {
    self.quit |= other.quit;
    self.redraw |= other.redraw;
    self.events.append(&mut other.events);
    self.commands.append(&mut other.commands);
    self.awaited_requests.append(&mut other.awaited_requests);
    self.inputs.append(&mut other.inputs);
  }
}

fn client_ready_events() -> Vec<UiEvent> {
  vec![
    UiEvent {
      name: "ConfigLoaded".to_owned(),
      ..UiEvent::default()
    },
    UiEvent {
      name: "ClientLoaded".to_owned(),
      ..UiEvent::default()
    },
  ]
}

fn last_error_changed_event() -> UiEvent {
  UiEvent {
    name: "LastErrorChanged".to_owned(),
    ..UiEvent::default()
  }
}

/// Mutable services shared by event handlers and runtime-command execution.
struct ClientContext<'a> {
  /// Mutable application/session state.
  session: &'a mut ClientSession,
  /// Current outer terminal size as `(width, height)`.
  outer_size: &'a mut (u16, u16),
  /// PTY viewport currently known by the client and server.
  viewport: &'a mut Viewport,
  /// Prefix/sequence key state machine.
  dispatcher: &'a mut KeyDispatcher,
  /// Outgoing server-request channel.
  sender: &'a Sender<ClientMessage>,
  /// Next request ID to assign.
  next_request_id: &'a mut u64,
  /// Lua configuration and callback interface.
  lua: &'a LuaConfig,
  /// Trace sink for event and performance diagnostics.
  trace: &'a Trace,
}

struct ConfigReloadContext<'a> {
  session: &'a mut ClientSession,
  outer_size: &'a mut (u16, u16),
  viewport: &'a mut Viewport,
  dispatcher: &'a mut KeyDispatcher,
  sender: &'a Sender<ClientMessage>,
  next_request_id: &'a mut u64,
  trace: &'a Trace,
}

/// Messages delivered to the main client loop.
enum ClientEvent {
  /// Keyboard, resize, or other terminal input.
  Input(Event),
  /// Message received from the server reader thread.
  Server(ServerMessage),
}

/// Creates the synthetic lifecycle events emitted after the initial handshake.
///
/// A newly created session receives creation events for its workspace and tabs;
/// every session receives change events for its active session and workspace, plus
/// a selection event for its active tab.
fn initial_session_events(session: &SessionSnapshot, created: bool) -> Vec<UiEvent> {
  let mut events = Vec::new();
  if created {
    events.push(UiEvent {
      name: "SessionCreated".to_owned(),
      session_number: Some(session.number.clone()),
      ..UiEvent::default()
    });
  }
  events.push(UiEvent {
    name: "SessionChanged".to_owned(),
    session_number: Some(session.number.clone()),
    ..UiEvent::default()
  });
  let Some(active_workspace) = session
    .workspaces
    .iter()
    .find(|workspace| workspace.id == session.active_workspace_id)
  else {
    return events;
  };
  let workspace_index = session
    .workspaces
    .iter()
    .position(|workspace| workspace.id == active_workspace.id)
    .map(|index| index + 1);
  if created {
    events.push(UiEvent {
      name: "WorkspaceCreated".to_owned(),
      session_number: Some(session.number.clone()),
      workspace_id: Some(active_workspace.id),
      workspace_index,
      ..UiEvent::default()
    });
    for (index, tab) in active_workspace.tabs.iter().enumerate() {
      events.push(UiEvent {
        name: "TabCreated".to_owned(),
        session_number: Some(session.number.clone()),
        workspace_id: Some(active_workspace.id),
        workspace_index,
        tab_id: Some(tab.id),
        index: Some(index + 1),
        ..UiEvent::default()
      });
    }
  }
  events.push(UiEvent {
    name: "WorkspaceChanged".to_owned(),
    session_number: Some(session.number.clone()),
    workspace_id: Some(active_workspace.id),
    workspace_index,
    ..UiEvent::default()
  });
  if let Some((index, tab)) = active_workspace
    .tabs
    .iter()
    .enumerate()
    .find(|(_, tab)| tab.id == active_workspace.active_tab_id)
  {
    events.push(UiEvent {
      name: "TabSelected".to_owned(),
      session_number: Some(session.number.clone()),
      workspace_id: Some(active_workspace.id),
      workspace_index,
      tab_id: Some(tab.id),
      index: Some(index + 1),
      ..UiEvent::default()
    });
  }
  events
}

struct ClientStartup {
  created_session: bool,
  commands: Vec<RuntimeCommand>,
}

/// Runs the demand-driven client event and render loop.
///
/// The loop renders once when `needs_draw` is set, then waits for input or
/// server messages. Each handler returns [`Effects`], which determines whether
/// state changed and whether another frame is needed. A bounded timeout also
/// lets the loop expire key sequences and temporary warnings.
///
/// The render phase assembles a [`ui::UiRender`] from the client session and
/// invokes `ratatui`'s `Terminal::draw`; event handling resumes only after the
/// frame is complete.
#[allow(clippy::too_many_arguments)] // The shared trace sink spans the loop and caller-side cleanup.
fn run_event_loop(
  terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
  mut config: lua::AppConfig,
  config_path: Option<PathBuf>,
  config_arguments: Vec<String>,
  reload_launch: lua::LaunchState,
  receiver: Receiver<ClientEvent>,
  sender: Sender<ClientMessage>,
  mut session: ClientSession,
  client_id: u64,
  startup: ClientStartup,
  trace: Trace,
) -> Result<(), Box<dyn std::error::Error>> {
  trace.mark("client-attached");
  let size = terminal.size()?;
  let mut outer_size = (size.width, size.height);
  let mut ui_options = traced_lua(&trace, "lua.sync_options initial", config.lua.sync_options())?;
  let initial_pane = ui::pane_size(outer_size.0, outer_size.1, &ui_options);
  let mut viewport = Viewport {
    rows: initial_pane.0.max(1),
    columns: initial_pane.1.max(1),
  };
  let mut next_request_id = 1;
  let mut reloader =
    config_path.map(|path| ConfigReloader::new(path, config_arguments, reload_launch));
  let mut dispatcher =
    KeyDispatcher::new(config.prefix_key, config.sequence_timeout, config.keymap.clone());
  let initial_events = initial_session_events(&session.snapshot, startup.created_session);
  let mut startup_effects = dispatch_ui_events(
    Effects {
      events: initial_events,
      commands: startup.commands,
      ..Effects::default()
    },
    &mut ClientContext {
      session: &mut session,
      outer_size: &mut outer_size,
      viewport: &mut viewport,
      dispatcher: &mut dispatcher,
      sender: &sender,
      next_request_id: &mut next_request_id,
      lua: &config.lua,
      trace: &trace,
    },
  )?;
  if startup_effects.quit {
    return Ok(());
  }
  let mut startup_requests: HashSet<u64> =
    startup_effects.awaited_requests.iter().copied().collect();
  let mut client_loaded = false;
  if startup_requests.is_empty() {
    let loaded = dispatch_ui_events(
      Effects {
        events: client_ready_events(),
        ..Effects::default()
      },
      &mut ClientContext {
        session: &mut session,
        outer_size: &mut outer_size,
        viewport: &mut viewport,
        dispatcher: &mut dispatcher,
        sender: &sender,
        next_request_id: &mut next_request_id,
        lua: &config.lua,
        trace: &trace,
      },
    )?;
    startup_requests.extend(loaded.awaited_requests.iter().copied());
    startup_effects.merge(loaded);
    client_loaded = true;
  }
  let mut needs_draw = client_loaded && startup_requests.is_empty();
  let mut last_draw = Instant::now();
  let mut reload_warning: Option<(String, Instant)> = None;

  'event_loop: loop {
    let now = Instant::now();
    if reload_warning
      .as_ref()
      .is_some_and(|(_, deadline)| now >= *deadline)
    {
      reload_warning = None;
      needs_draw = true;
    }
    let client_ready = client_loaded && startup_requests.is_empty();
    let reload_result = if client_ready {
      if config.lua.take_config_reload_request() {
        Some(reloader.as_mut().map_or_else(
          || Err(mlua::Error::external("no file-backed config is available to reload")),
          ConfigReloader::reload,
        ))
      } else if config.live_reload {
        reloader
          .as_mut()
          .and_then(|reloader| reloader.poll(true, now))
      } else {
        None
      }
    } else {
      None
    };
    if let Some(reload_result) = reload_result {
      match reload_result {
        Ok(candidate) => {
          match activate_reloaded_config(candidate, &mut config, ConfigReloadContext {
            session: &mut session,
            outer_size: &mut outer_size,
            viewport: &mut viewport,
            dispatcher: &mut dispatcher,
            sender: &sender,
            next_request_id: &mut next_request_id,
            trace: &trace,
          }) {
            Ok(effects) => {
              reload_warning = None;
              needs_draw |= effects.redraw;
              if effects.quit {
                break 'event_loop;
              }
            }
            Err(error) => {
              trace.error("client.config_reload_callback", error.as_ref());
              reload_warning =
                Some((format!("Config reload failed: {error}"), now + Duration::from_secs(4)));
              needs_draw = true;
            }
          }
        }
        Err(error) => {
          trace.error("client.config_reload", &error);
          reload_warning =
            Some((format!("Config reload failed: {error}"), now + Duration::from_secs(4)));
          needs_draw = true;
        }
      }
    }
    if !client_loaded || !startup_requests.is_empty() {
      needs_draw = false;
    }
    if needs_draw {
      let size = terminal.size()?;
      outer_size = (size.width, size.height);
      ui_options = traced_lua(&trace, "lua.sync_options redraw", config.lua.sync_options())?;
      session.which_key_options = ui_options.which;
      let pane = ui::pane_size(outer_size.0, outer_size.1, &ui_options);
      let new_viewport = Viewport {
        rows: pane.0.max(1),
        columns: pane.1.max(1),
      };
      if new_viewport != viewport {
        viewport = new_viewport;
        session.resize(viewport);
        send_request(&sender, &mut next_request_id, ClientRequest::Resize(viewport))?;
      }
      traced_lua(
        &trace,
        "lua.sync_state redraw",
        config.lua.sync_state(&session.snapshot_for_lua(
          dispatcher.is_leader(),
          outer_size.0,
          outer_size.1,
        )),
      )?;
      let active_terminal = session
        .active_terminal()
        .ok_or("active Tab has no terminal snapshot")?;
      let modal_display = session.modal_display();
      let modal = modal_display.as_ref().map(|display| ui::ModalOverlay {
        title: &display.title,
        query: display.query.as_deref(),
        rows: &display.rows,
        selected_row: display.selected_row,
        footer: &display.footer,
      });
      let key_warning = session
        .key_warning
        .as_ref()
        .filter(|(_, deadline)| Instant::now() < *deadline)
        .map(|(warning, _)| warning.as_str());
      let reload_warning = reload_warning
        .as_ref()
        .filter(|(_, deadline)| Instant::now() < *deadline)
        .map(|(warning, _)| warning.as_str());
      let ui_frame = ui::UiRender {
        screen: active_terminal.emulator.grid(),
        cursor_visible: config.lua.focused_ui().is_none()
          && active_terminal.emulator.cursor_visible(),
        leader_mode: dispatcher.is_leader(),
        modal,
        which_key: WhichKeyPopup {
          prefix: dispatcher.sequence().to_vec(),
          completions: if key_warning.is_some() {
            Vec::new()
          } else {
            dispatcher.completions()
          },
          scroll_offset: session.which_key_scroll,
          options: ui_options.which,
        },
        key_warning,
        reload_warning,
        options: ui_options,
        lua: &config.lua,
        trace: &trace,
      };
      let draw_started = Instant::now();
      let mut draw_error = None;
      terminal
        .draw(|frame| {
          if let Err(error) = ui::draw(frame, &ui_frame) {
            draw_error = Some(error);
          }
        })
        .inspect_err(|error| {
          trace.error("terminal.draw", error);
        })?;
      if let Some(error) = draw_error {
        trace.error("ui.draw", &error);
        return Err(error.into());
      }
      trace.duration("client-terminal-draw", draw_started.elapsed(), "");
      needs_draw = false;
      last_draw = Instant::now();
    }

    let timeout = dispatcher
      .time_until_timeout(Instant::now())
      .unwrap_or(Duration::from_millis(250))
      .min(Duration::from_millis(250));
    match receiver.recv_timeout(timeout) {
      Ok(ClientEvent::Input(event)) => {
        let event_description = format!("{event:?}");
        trace.mark(&format!("client-input-start event={event_description}"));
        let effects = {
          let mut context = ClientContext {
            session: &mut session,
            outer_size: &mut outer_size,
            viewport: &mut viewport,
            dispatcher: &mut dispatcher,
            sender: &sender,
            next_request_id: &mut next_request_id,
            lua: &config.lua,
            trace: &trace,
          };
          let result = handle_input(event, &mut context);
          if let Err(error) = &result {
            context
              .trace
              .error(&format!("client.handle_input event={event_description}"), error.as_ref());
          }
          result?
        };
        trace.mark("client-input-complete");
        needs_draw |= effects.redraw;
        if effects.quit {
          break 'event_loop;
        }
        let effects = dispatch_ui_events(effects, &mut ClientContext {
          session: &mut session,
          outer_size: &mut outer_size,
          viewport: &mut viewport,
          dispatcher: &mut dispatcher,
          sender: &sender,
          next_request_id: &mut next_request_id,
          lua: &config.lua,
          trace: &trace,
        })?;
        if !client_loaded || !startup_requests.is_empty() {
          startup_requests.extend(effects.awaited_requests.iter().copied());
        }
        needs_draw |= effects.redraw && client_loaded && startup_requests.is_empty();
        if effects.quit {
          break 'event_loop;
        }
      }
      Ok(ClientEvent::Server(message)) => {
        let session_names = match &message {
          ServerMessage::SessionList { sessions } => Some(
            sessions
              .iter()
              .map(|session| session.number.clone())
              .collect::<Vec<_>>(),
          ),
          _ => None,
        };
        let message_label = match &message {
          ServerMessage::StateChanged { .. } => "state-changed",
          ServerMessage::Reply { id, .. } => {
            trace.mark(&format!("client-server-reply-received id={id}"));
            "reply"
          }
          ServerMessage::TerminalChanged(_) => "terminal-changed",
          ServerMessage::TerminalOutput { .. } => "terminal-output",
          _ => "other",
        };
        trace.mark(&format!("client-server-message-received type={message_label}"));
        if let ServerMessage::Reply { id, .. } = &message {
          startup_requests.remove(id);
        }
        let mut effects = handle_server_message(message, &mut session);
        if let Some(session_names) = session_names {
          let commands = config.lua.start_session_picker(&session_names)?;
          let picker_effects = execute_runtime_commands(commands, &mut ClientContext {
            session: &mut session,
            outer_size: &mut outer_size,
            viewport: &mut viewport,
            dispatcher: &mut dispatcher,
            sender: &sender,
            next_request_id: &mut next_request_id,
            lua: &config.lua,
            trace: &trace,
          })?;
          effects.merge(picker_effects);
        }
        for (tab_id, input) in &effects.inputs {
          let _ = tab_id;
          send_request(&sender, &mut next_request_id, ClientRequest::Input(input.clone()))?;
        }
        if !effects.events.is_empty() || !effects.commands.is_empty() {
          effects = dispatch_ui_events(effects, &mut ClientContext {
            session: &mut session,
            outer_size: &mut outer_size,
            viewport: &mut viewport,
            dispatcher: &mut dispatcher,
            sender: &sender,
            next_request_id: &mut next_request_id,
            lua: &config.lua,
            trace: &trace,
          })?;
        }
        if !client_loaded || !startup_requests.is_empty() {
          startup_requests.extend(effects.awaited_requests.iter().copied());
        }
        if !client_loaded && startup_requests.is_empty() {
          let loaded = dispatch_ui_events(
            Effects {
              events: client_ready_events(),
              ..Effects::default()
            },
            &mut ClientContext {
              session: &mut session,
              outer_size: &mut outer_size,
              viewport: &mut viewport,
              dispatcher: &mut dispatcher,
              sender: &sender,
              next_request_id: &mut next_request_id,
              lua: &config.lua,
              trace: &trace,
            },
          )?;
          startup_requests.extend(loaded.awaited_requests.iter().copied());
          effects.merge(loaded);
          client_loaded = true;
          needs_draw = startup_requests.is_empty();
        }
        needs_draw |= effects.redraw && client_loaded && startup_requests.is_empty();
        if effects.quit {
          break 'event_loop;
        }
      }
      Err(RecvTimeoutError::Timeout) => {
        let now = Instant::now();
        needs_draw |= config.lua.expire_ui_toasts(now);
        let mut lifecycle_effects = execute_pending_ui_lifecycle_callbacks(&mut ClientContext {
          session: &mut session,
          outer_size: &mut outer_size,
          viewport: &mut viewport,
          dispatcher: &mut dispatcher,
          sender: &sender,
          next_request_id: &mut next_request_id,
          lua: &config.lua,
          trace: &trace,
        })?;
        lifecycle_effects = dispatch_ui_events(lifecycle_effects, &mut ClientContext {
          session: &mut session,
          outer_size: &mut outer_size,
          viewport: &mut viewport,
          dispatcher: &mut dispatcher,
          sender: &sender,
          next_request_id: &mut next_request_id,
          lua: &config.lua,
          trace: &trace,
        })?;
        if lifecycle_effects.quit {
          break 'event_loop;
        }
        needs_draw |= lifecycle_effects.redraw;
        if let Some(timeout) = dispatcher.expire(now) {
          match timeout {
            KeyTimeout::Execute(callback) => {
              trace.mark("lua-key-timeout-callback-start");
              let mut effects = match config.lua.invoke_key_callback(&callback) {
                Ok(commands) => execute_runtime_commands(commands, &mut ClientContext {
                  session: &mut session,
                  outer_size: &mut outer_size,
                  viewport: &mut viewport,
                  dispatcher: &mut dispatcher,
                  sender: &sender,
                  next_request_id: &mut next_request_id,
                  lua: &config.lua,
                  trace: &trace,
                })?,
                Err(error) => {
                  trace.error("lua.key_callback_timeout", &error);
                  session.key_warning = Some((
                    format!("Key callback: {error}"),
                    Instant::now() + Duration::from_secs(3),
                  ));
                  Effects::default()
                }
              };
              trace.mark("lua-key-timeout-callback-complete");
              effects.redraw = true;
              effects.events.push(UiEvent {
                name: "LeaderModeChanged".to_owned(),
                active: Some(false),
                ..UiEvent::default()
              });
              let effects = dispatch_ui_events(effects, &mut ClientContext {
                session: &mut session,
                outer_size: &mut outer_size,
                viewport: &mut viewport,
                dispatcher: &mut dispatcher,
                sender: &sender,
                next_request_id: &mut next_request_id,
                lua: &config.lua,
                trace: &trace,
              })?;
              if effects.quit {
                break 'event_loop;
              }
              needs_draw |= effects.redraw;
            }
            KeyTimeout::LeaderExpired => {
              needs_draw = true;
              let effects = dispatch_ui_events(
                Effects {
                  redraw: true,
                  events: vec![UiEvent {
                    name: "LeaderModeChanged".to_owned(),
                    active: Some(false),
                    ..UiEvent::default()
                  }],
                  ..Effects::default()
                },
                &mut ClientContext {
                  session: &mut session,
                  outer_size: &mut outer_size,
                  viewport: &mut viewport,
                  dispatcher: &mut dispatcher,
                  sender: &sender,
                  next_request_id: &mut next_request_id,
                  lua: &config.lua,
                  trace: &trace,
                },
              )?;
              needs_draw |= effects.redraw;
            }
          }
        }
        if session
          .key_warning
          .as_ref()
          .is_some_and(|(_, deadline)| now >= *deadline)
        {
          session.key_warning = None;
          needs_draw = true;
        }
        if last_draw.elapsed() > Duration::from_secs(60) {
          needs_draw = true;
        }
      }
      Err(RecvTimeoutError::Disconnected) => break,
    }
  }
  trace.mark(&format!("client-detached-{client_id}"));
  Ok(())
}

/// Starts the thread that decodes server messages and forwards them to the
/// main event loop. A read failure is represented as `ServerStopping` so the
/// loop can shut down through its normal event path.
fn spawn_server_reader(
  mut reader: impl io::Read + Send + 'static,
  sender: Sender<ClientEvent>,
) -> io::Result<()> {
  thread::Builder::new()
    .name("zmux-server-reader".to_owned())
    .spawn(move || {
      loop {
        match read_frame::<_, ServerMessage>(&mut reader) {
          Ok(message) => {
            if sender.send(ClientEvent::Server(message)).is_err() {
              break;
            }
          }
          Err(_) => {
            let _ = sender.send(ClientEvent::Server(ServerMessage::ServerStopping));
            break;
          }
        }
      }
    })?;
  Ok(())
}

/// Starts the thread that serializes outgoing client messages.
///
/// The returned sender is non-blocking with respect to socket writes from the
/// event loop; the writer thread reports a failed connection as
/// `ServerStopping`.
fn spawn_server_writer(
  mut writer: impl io::Write + Send + 'static,
  sender: Sender<ClientEvent>,
) -> io::Result<Sender<ClientMessage>> {
  let (outgoing, receiver) = mpsc::channel::<ClientMessage>();
  thread::Builder::new()
    .name("zmux-server-writer".to_owned())
    .spawn(move || {
      while let Ok(message) = receiver.recv() {
        if write_frame(&mut writer, &message).is_err() {
          let _ = sender.send(ClientEvent::Server(ServerMessage::ServerStopping));
          break;
        }
      }
    })?;
  Ok(outgoing)
}

/// Starts the thread that reads crossterm events and forwards them to the loop.
fn drain_pending_input(trace: &Trace) -> io::Result<usize> {
  // Give bytes already emitted by the terminal a short opportunity to arrive,
  // then consume everything currently pending while raw mode is still active.
  let mut count = 0;
  while event::poll(Duration::from_millis(10))? {
    let event = event::read()?;
    trace.mark(&format!("shutdown-drained-event {event:?}"));
    count += 1;
    while event::poll(Duration::ZERO)? {
      let event = event::read()?;
      trace.mark(&format!("shutdown-drained-event {event:?}"));
      count += 1;
    }
  }
  Ok(count)
}

fn spawn_input_reader(
  sender: Sender<ClientEvent>,
  stop: Arc<AtomicBool>,
  trace: Trace,
) -> io::Result<thread::JoinHandle<()>> {
  thread::Builder::new()
    .name("zmux-input-reader".to_owned())
    .spawn(move || {
      while !stop.load(Ordering::Relaxed) {
        match event::poll(Duration::from_millis(50)) {
          Ok(true) => match event::read() {
            Ok(event) if !stop.load(Ordering::Relaxed) => {
              trace.mark(&format!("input-reader-event {event:?}"));
              if sender.send(ClientEvent::Input(event)).is_err() {
                break;
              }
            }
            Ok(event) => {
              trace.mark(&format!("input-reader-dropped-after-stop {event:?}"));
            }
            Err(error) => {
              trace.mark(&format!("input-reader-error {error}"));
              break;
            }
          },
          Ok(false) => {}
          Err(_) => break,
        }
      }
    })
}

/// Applies one server message to local state and returns its UI effects.
///
/// Active terminal output redraws immediately; output for an inactive tab is
/// still parsed but waits until that tab becomes visible. State changes and
/// replies redraw, while detach/stop messages terminate the client.
fn handle_server_message(message: ServerMessage, session: &mut ClientSession) -> Effects {
  match message {
    ServerMessage::StateChanged {
      session: snapshot,
      terminals,
    } => {
      let mut events = diff_session_state(&session.snapshot, &snapshot);
      session.set_snapshot(snapshot, terminals);
      if session.set_last_error(None) {
        events.push(last_error_changed_event());
      }
      Effects {
        redraw: true,
        events,
        ..Effects::default()
      }
    }
    ServerMessage::ClipboardStore { text, .. } => {
      let mut effects = Effects {
        redraw: true,
        ..Effects::default()
      };
      if let Err(error) = SystemClipboard.write(&text)
        && session.set_last_error(Some(format!("clipboard: {error}")))
      {
        effects.events.push(last_error_changed_event());
      }
      effects
    }
    ServerMessage::TerminalOutput { tab_id, bytes } => {
      let active = session.active_tab().is_some_and(|tab| tab.id == tab_id);
      let inputs = session.process_output(tab_id, &bytes);
      Effects {
        redraw: active,
        inputs: inputs.into_iter().map(|input| (tab_id, input)).collect(),
        ..Effects::default()
      }
    }
    ServerMessage::TerminalChanged(snapshot) => {
      session
        .terminals
        .insert(snapshot.tab_id, TerminalView::from_snapshot(snapshot));
      Effects {
        redraw: true,
        ..Effects::default()
      }
    }
    ServerMessage::Reply {
      result: Err(error), ..
    } => {
      let mut effects = Effects {
        redraw: true,
        ..Effects::default()
      };
      if session.set_last_error(Some(error)) {
        effects.events.push(last_error_changed_event());
      }
      effects
    }
    ServerMessage::Reply { result: Ok(()), .. } => {
      let mut effects = Effects {
        redraw: true,
        ..Effects::default()
      };
      if session.set_last_error(None) {
        effects.events.push(last_error_changed_event());
      }
      effects
    }
    ServerMessage::SessionList { .. } => Effects::default(),
    ServerMessage::SessionClosed => Effects {
      quit: true,
      events: vec![UiEvent {
        name: "SessionClosed".to_owned(),
        session_number: Some(session.snapshot.number.clone()),
        ..UiEvent::default()
      }],
      ..Effects::default()
    },
    ServerMessage::Detached | ServerMessage::ServerStopping => Effects {
      quit: true,
      ..Effects::default()
    },
    ServerMessage::HelloAccepted { .. }
    | ServerMessage::HelloRejected { .. }
    | ServerMessage::InitialState { .. }
    | ServerMessage::AdminResult { .. }
    | ServerMessage::HeadlessReply { .. } => Effects::default(),
  }
}

/// Computes Lua lifecycle events between two server snapshots.
///
/// The diff covers sessions, workspaces, tabs, titles, process exits, and
/// active workspace/tab changes. It compares stable IDs rather than positions
/// so reordering does not look like deletion and recreation.
fn diff_session_state(old: &SessionSnapshot, new: &SessionSnapshot) -> Vec<UiEvent> {
  let mut events = Vec::new();
  if old.number != new.number {
    events.push(UiEvent {
      name: "SessionClosed".to_owned(),
      session_number: Some(old.number.clone()),
      ..UiEvent::default()
    });
    events.push(UiEvent {
      name: "SessionChanged".to_owned(),
      session_number: Some(new.number.clone()),
      ..UiEvent::default()
    });
  }
  for (index, workspace) in new.workspaces.iter().enumerate() {
    if !old
      .workspaces
      .iter()
      .any(|previous| previous.id == workspace.id)
    {
      events.push(UiEvent {
        name: "WorkspaceCreated".to_owned(),
        session_number: Some(new.number.clone()),
        workspace_id: Some(workspace.id),
        workspace_index: Some(index + 1),
        ..UiEvent::default()
      });
    }
  }
  for (index, workspace) in old.workspaces.iter().enumerate() {
    if !new
      .workspaces
      .iter()
      .any(|current| current.id == workspace.id)
    {
      events.push(UiEvent {
        name: "WorkspaceClosed".to_owned(),
        session_number: Some(new.number.clone()),
        workspace_id: Some(workspace.id),
        workspace_index: Some(index + 1),
        ..UiEvent::default()
      });
    }
  }

  for (workspace_index, workspace) in new.workspaces.iter().enumerate() {
    for (tab_index, tab) in workspace.tabs.iter().enumerate() {
      let previous = old
        .workspaces
        .iter()
        .flat_map(|workspace| workspace.tabs.iter())
        .find(|previous| previous.id == tab.id);
      if previous.is_none() {
        events.push(UiEvent {
          name: "TabCreated".to_owned(),
          session_number: Some(new.number.clone()),
          workspace_id: Some(workspace.id),
          workspace_index: Some(workspace_index + 1),
          tab_id: Some(tab.id),
          index: Some(tab_index + 1),
          ..UiEvent::default()
        });
      }
      if let Some(previous) = previous {
        if previous.title != tab.title {
          events.push(UiEvent {
            name: "TerminalTitleChanged".to_owned(),
            session_number: Some(new.number.clone()),
            workspace_id: Some(workspace.id),
            tab_id: Some(tab.id),
            title: Some(tab.title.clone()),
            ..UiEvent::default()
          });
        }
        if previous.exit_code.is_none() && tab.exit_code.is_some() {
          events.push(UiEvent {
            name: "ProcessExited".to_owned(),
            session_number: Some(new.number.clone()),
            workspace_id: Some(workspace.id),
            workspace_index: Some(workspace_index + 1),
            tab_id: Some(tab.id),
            index: Some(tab_index + 1),
            exit_code: tab.exit_code,
            ..UiEvent::default()
          });
        }
      }
    }
  }
  for (workspace_index, workspace) in old.workspaces.iter().enumerate() {
    for (tab_index, tab) in workspace.tabs.iter().enumerate() {
      if !new
        .workspaces
        .iter()
        .flat_map(|workspace| workspace.tabs.iter())
        .any(|current| current.id == tab.id)
      {
        events.push(UiEvent {
          name: "TabClosed".to_owned(),
          session_number: Some(new.number.clone()),
          workspace_id: Some(workspace.id),
          workspace_index: Some(workspace_index + 1),
          tab_id: Some(tab.id),
          index: Some(tab_index + 1),
          ..UiEvent::default()
        });
      }
    }
  }

  if old.active_workspace_id != new.active_workspace_id {
    let workspace = new
      .workspaces
      .iter()
      .find(|workspace| workspace.id == new.active_workspace_id);
    events.push(UiEvent {
      name: "WorkspaceChanged".to_owned(),
      session_number: Some(new.number.clone()),
      workspace_id: Some(new.active_workspace_id),
      workspace_index: workspace.and_then(|workspace| {
        new
          .workspaces
          .iter()
          .position(|candidate| candidate.id == workspace.id)
          .map(|index| index + 1)
      }),
      previous_workspace_id: Some(old.active_workspace_id),
      ..UiEvent::default()
    });
  }
  let previous_tab = old
    .workspaces
    .iter()
    .find(|workspace| workspace.id == old.active_workspace_id)
    .map(|workspace| workspace.active_tab_id);
  let current_tab = new
    .workspaces
    .iter()
    .find(|workspace| workspace.id == new.active_workspace_id)
    .map(|workspace| workspace.active_tab_id);
  if previous_tab != current_tab {
    let workspace = new
      .workspaces
      .iter()
      .find(|workspace| workspace.id == new.active_workspace_id);
    let index = workspace.and_then(|workspace| {
      workspace
        .tabs
        .iter()
        .position(|tab| Some(tab.id) == current_tab)
        .map(|index| index + 1)
    });
    let previous_index = old
      .workspaces
      .iter()
      .find(|workspace| workspace.id == old.active_workspace_id)
      .and_then(|workspace| {
        workspace
          .tabs
          .iter()
          .position(|tab| Some(tab.id) == previous_tab)
          .map(|index| index + 1)
      });
    events.push(UiEvent {
      name: "TabSelected".to_owned(),
      session_number: Some(new.number.clone()),
      workspace_id: Some(new.active_workspace_id),
      tab_id: current_tab,
      index,
      previous_index,
      ..UiEvent::default()
    });
  }
  events
}

fn execute_pending_ui_lifecycle_callbacks(
  context: &mut ClientContext<'_>,
) -> Result<Effects, Box<dyn std::error::Error>> {
  let commands = match context.lua.flush_ui_lifecycle_callbacks() {
    Ok(commands) => commands,
    Err(error) => {
      context.trace.error("lua.ui_lifecycle_callback", &error);
      context.session.key_warning =
        Some((format!("UI lifecycle callback: {error}"), Instant::now() + Duration::from_secs(3)));
      return Ok(Effects {
        redraw: true,
        ..Effects::default()
      });
    }
  };
  execute_runtime_commands(commands, context)
}

/// Routes one terminal event through modal, focused UI, key dispatch, and resize
/// handling.
///
/// Modals take precedence. Outside global leader mode, a focused UI Element's
/// direct binding gets first chance; unmatched keys fall through to the global
/// dispatcher, but are never forwarded to the PTY while UI focus is held.
fn handle_input(
  event: Event,
  context: &mut ClientContext<'_>,
) -> Result<Effects, Box<dyn std::error::Error>> {
  if let Event::Key(key) = &event
    && key.kind == KeyEventKind::Release
  {
    if let Some((code, commands)) = context.session.pending_shutdown.take() {
      if code == key.code {
        context
          .trace
          .mark(&format!("shutdown-key-released {key:?}"));
        return execute_runtime_commands(commands, context);
      }
      context.session.pending_shutdown = Some((code, commands));
    }
    return Ok(Effects::default());
  }
  if context.session.pending_shutdown.is_some() {
    context
      .trace
      .mark(&format!("shutdown-suppressed-event {event:?}"));
    return Ok(Effects::default());
  }

  let leader_input = matches!(&event, Event::Key(key) if context.dispatcher.is_leader()
        || context.dispatcher.is_prefix_key(*key));
  if context.session.workspace_modal.is_some()
    && !leader_input
    && let Event::Key(key) = &event
  {
    return handle_workspace_modal_key(*key, context);
  }
  if !leader_input
    && context.lua.focused_ui_captures_input()
    && let Event::Key(key) = &event
    && matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat)
  {
    let stroke = KeyStroke::from_crossterm(*key);
    let binding = stroke.and_then(|stroke| {
      context
        .lua
        .focused_ui_binding(stroke)
        .or_else(|| context.lua.focused_ui_on_key())
    });
    if let Some((_, callback, handle)) = binding {
      context
        .trace
        .mark(&format!("modal-ui-key-callback-start key={key:?}"));
      let effects = match context.lua.invoke_ui_key_callback(&callback, handle, *key) {
        Ok(commands) => execute_runtime_commands(commands, context)?,
        Err(error) => {
          context.trace.error("lua.ui_key_callback", &error);
          context.session.key_warning =
            Some((format!("UI key callback: {error}"), Instant::now() + Duration::from_secs(3)));
          Effects {
            redraw: true,
            ..Effects::default()
          }
        }
      };
      context.trace.mark("modal-ui-key-callback-complete");
      return Ok(effects);
    }
    if key.code == crossterm::event::KeyCode::Esc
      && key.modifiers.is_empty()
      && context.lua.dismiss_focused_ui()
    {
      let mut effects = execute_pending_ui_lifecycle_callbacks(context)?;
      effects.redraw = true;
      return Ok(effects);
    }
    return Ok(Effects::default());
  }
  if !leader_input
    && let Event::Key(key) = &event
    && matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat)
    && context.lua.focused_ui().is_some()
  {
    let stroke = KeyStroke::from_crossterm(*key);
    let binding = stroke.and_then(|stroke| {
      context
        .lua
        .focused_ui_binding(stroke)
        .or_else(|| context.lua.focused_ui_on_key())
    });
    if let Some((_, callback, handle)) = binding {
      context
        .trace
        .mark(&format!("ui-key-callback-start key={key:?}"));
      let effects = match context.lua.invoke_ui_key_callback(&callback, handle, *key) {
        Ok(commands) => execute_runtime_commands(commands, context)?,
        Err(error) => {
          context.trace.error("lua.ui_key_callback", &error);
          context.session.key_warning =
            Some((format!("UI key callback: {error}"), Instant::now() + Duration::from_secs(3)));
          Effects {
            redraw: true,
            ..Effects::default()
          }
        }
      };
      context.trace.mark("ui-key-callback-complete");
      return Ok(effects);
    }
    if key.code == crossterm::event::KeyCode::Esc
      && key.modifiers.is_empty()
      && context.lua.blur_focused_ui()
    {
      let mut effects = execute_pending_ui_lifecycle_callbacks(context)?;
      effects.redraw = true;
      return Ok(effects);
    }
  }
  if context.dispatcher.is_leader()
    && let Event::Key(key) = &event
    && matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat)
    && matches!(key_notation::text_character(*key), Some('[') | Some(']'))
  {
    let popup = WhichKeyPopup {
      prefix: context.dispatcher.sequence().to_vec(),
      completions: context.dispatcher.completions(),
      scroll_offset: context.session.which_key_scroll,
      options: context.session.which_key_options,
    };
    let viewport = Rect::new(0, 0, context.outer_size.0, context.outer_size.1);
    if popup.can_scroll(viewport) {
      let max_scroll = popup.max_scroll(viewport);
      context.session.which_key_scroll = match key_notation::text_character(*key) {
        Some('[') => context.session.which_key_scroll.saturating_sub(1),
        Some(']') => context
          .session
          .which_key_scroll
          .saturating_add(1)
          .min(max_scroll),
        _ => context.session.which_key_scroll,
      };
      return Ok(Effects {
        redraw: true,
        ..Effects::default()
      });
    }
  }
  match event {
    Event::Key(key) if key.kind != KeyEventKind::Release => {
      context.trace.mark("client-key-dispatched");
      let now = Instant::now();
      let was_leader = context.dispatcher.is_leader();
      context.trace.mark(&format!("input-dispatch-event {key:?}"));
      let outcome = context.dispatcher.handle_event(key, now);
      let outcome_name = match &outcome {
        KeyOutcome::PrefixEntered => "prefix-entered",
        KeyOutcome::PrefixCancelled => "prefix-cancelled",
        KeyOutcome::Execute(_) => "execute-callback",
        KeyOutcome::Forward(_) => "forward-to-pty",
        KeyOutcome::Unbound(_) => "unbound",
        KeyOutcome::Ignored => "ignored",
      };
      context.trace.mark(&format!(
        "key-dispatch-outcome outcome={outcome_name} leader={}",
        context.dispatcher.is_leader()
      ));
      let leader_changed = was_leader != context.dispatcher.is_leader();
      if leader_changed && !context.dispatcher.is_leader() {
        context.session.which_key_scroll = 0;
      }
      let mut effects = Effects::default();
      match outcome {
        KeyOutcome::PrefixEntered => {
          context.session.which_key_scroll = 0;
          effects.redraw = true;
          effects.events.push(UiEvent {
            name: "LeaderModeChanged".to_owned(),
            active: Some(true),
            ..UiEvent::default()
          });
        }
        KeyOutcome::PrefixCancelled => {
          effects.redraw = true;
          effects.events.push(UiEvent {
            name: "LeaderModeChanged".to_owned(),
            active: Some(false),
            ..UiEvent::default()
          });
        }
        KeyOutcome::Execute(callback) => {
          effects.redraw = true;
          context
            .trace
            .mark(&format!("lua-key-callback-start key={key:?}"));
          match context.lua.invoke_key_callback(&callback) {
            Ok(commands) => {
              context
                .trace
                .mark(&format!("lua-key-callback-complete commands={}", commands.len()));
              if commands.iter().any(|command| {
                matches!(command, RuntimeCommand::Detach | RuntimeCommand::StopServer)
              }) {
                context
                  .trace
                  .mark(&format!("shutdown-waiting-for-key-release {key:?}"));
                context.session.pending_shutdown = Some((key.code, commands));
              } else {
                effects.merge(execute_runtime_commands(commands, context)?);
              }
            }
            Err(error) => {
              context.trace.error("lua.key_callback", &error);
              context.session.key_warning =
                Some((format!("Key callback: {error}"), now + Duration::from_secs(3)));
              effects.redraw = true;
            }
          }
          effects.redraw |= leader_changed;
          if leader_changed {
            effects.events.push(UiEvent {
              name: "LeaderModeChanged".to_owned(),
              active: Some(false),
              ..UiEvent::default()
            });
          }
        }
        KeyOutcome::Forward(bytes) => {
          if context.lua.focused_ui().is_some() {
            context.trace.mark("focused-ui-suppressed-pty-forward");
          } else {
            context
              .trace
              .mark(&format!("input-forwarded bytes={bytes:?}"));
            send_request(context.sender, context.next_request_id, ClientRequest::Input(bytes))?;
          }
        }
        KeyOutcome::Unbound(key) => {
          context.session.key_warning =
            Some((format!("Unbound key: {key}"), now + Duration::from_secs(3)));
          effects.redraw = true;
          if leader_changed {
            effects.events.push(UiEvent {
              name: "LeaderModeChanged".to_owned(),
              active: Some(false),
              ..UiEvent::default()
            });
          }
        }
        KeyOutcome::Ignored => effects.redraw |= leader_changed || context.dispatcher.is_leader(),
      }
      Ok(effects)
    }
    Event::Paste(text) => {
      if context.dispatcher.is_leader() {
        return Ok(Effects::default());
      }
      if let Some((_, callback, handle)) = context.lua.focused_ui_on_paste() {
        let commands = match context
          .lua
          .invoke_ui_paste_callback(&callback, handle, &text)
        {
          Ok(commands) => commands,
          Err(error) => {
            context.trace.error("lua.ui_paste_callback", &error);
            context.session.key_warning = Some((
              format!("UI paste callback: {error}"),
              Instant::now() + Duration::from_secs(3),
            ));
            return Ok(Effects {
              redraw: true,
              ..Effects::default()
            });
          }
        };
        return execute_runtime_commands(commands, context);
      }
      if context.lua.focused_ui_captures_input() {
        return Ok(Effects::default());
      }
      let bytes = context.session.encode_paste(&text);
      send_request(context.sender, context.next_request_id, ClientRequest::Input(bytes))?;
      Ok(Effects::default())
    }
    Event::Resize(width, height) => {
      *context.outer_size = (width, height);
      let options =
        traced_lua(context.trace, "lua.sync_options terminal resize", context.lua.sync_options())?;
      let pane = ui::pane_size(width, height, &options);
      let viewport = Viewport {
        rows: pane.0.max(1),
        columns: pane.1.max(1),
      };
      if viewport != *context.viewport {
        *context.viewport = viewport;
        context.session.resize(viewport);
        send_request(context.sender, context.next_request_id, ClientRequest::Resize(viewport))?;
      }
      Ok(Effects {
        redraw: true,
        events: vec![UiEvent {
          name: "TerminalResized".to_owned(),
          rows: Some(height),
          columns: Some(width),
          ..UiEvent::default()
        }],
        ..Effects::default()
      })
    }
    _ => Ok(Effects::default()),
  }
}

/// Handles keyboard input for workspace forms and directory selection.
///
/// The form delegates directory browsing to [`DirectoryPicker`], while Enter
/// always submits the current create/edit values.
fn handle_workspace_modal_key(
  key: crossterm::event::KeyEvent,
  context: &mut ClientContext<'_>,
) -> Result<Effects, Box<dyn std::error::Error>> {
  if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
    return Ok(Effects::default());
  }
  let Some(modal) = context.session.workspace_modal.take() else {
    return Ok(Effects::default());
  };
  match modal {
    WorkspaceModal::Form(mut form) => match key.code {
      crossterm::event::KeyCode::Esc => Ok(Effects {
        redraw: true,
        ..Effects::default()
      }),
      crossterm::event::KeyCode::Tab => {
        let backwards = key
          .modifiers
          .contains(crossterm::event::KeyModifiers::SHIFT);
        form.field = match (form.field, backwards) {
          (WorkspaceField::Directory, false) | (WorkspaceField::Name, true) => WorkspaceField::Name,
          (WorkspaceField::Name, false) | (WorkspaceField::Directory, true) => {
            WorkspaceField::Directory
          }
        };
        form.editing = false;
        context.session.workspace_modal = Some(WorkspaceModal::Form(form));
        Ok(Effects {
          redraw: true,
          ..Effects::default()
        })
      }
      crossterm::event::KeyCode::Char(_)
        if !form.editing && key_notation::text_character(key) == Some('e') =>
      {
        let mut last_error_changed = false;
        match form.field {
          WorkspaceField::Directory => match DirectoryPicker::new(form) {
            Ok(picker) => {
              context.session.workspace_modal = Some(WorkspaceModal::Directory(picker));
            }
            Err(error) => {
              last_error_changed = context.session.set_last_error(Some(error.to_string()));
              context.session.workspace_modal = None;
            }
          },
          WorkspaceField::Name => {
            form.editing = true;
            context.session.workspace_modal = Some(WorkspaceModal::Form(form));
          }
        }
        let mut effects = Effects {
          redraw: true,
          ..Effects::default()
        };
        if last_error_changed {
          effects.events.push(last_error_changed_event());
        }
        Ok(effects)
      }
      crossterm::event::KeyCode::Enter => {
        let name = (!form.name.trim().is_empty()).then_some(form.name);
        let request = match form.mode {
          WorkspaceDialogMode::Create => ClientRequest::CreateWorkspace {
            working_directory: form.working_directory,
            name,
          },
          WorkspaceDialogMode::Edit(id) => ClientRequest::EditWorkspace {
            id,
            working_directory: form.working_directory,
            name,
          },
        };
        send_request(context.sender, context.next_request_id, request)?;
        context.session.workspace_modal = None;
        let last_error_changed = context.session.set_last_error(None);
        let mut effects = Effects {
          redraw: true,
          ..Effects::default()
        };
        if last_error_changed {
          effects.events.push(last_error_changed_event());
        }
        Ok(effects)
      }
      crossterm::event::KeyCode::Backspace
        if form.field == WorkspaceField::Name && form.editing =>
      {
        form.name.pop();
        context.session.workspace_modal = Some(WorkspaceModal::Form(form));
        Ok(Effects {
          redraw: true,
          ..Effects::default()
        })
      }
      crossterm::event::KeyCode::Char(_)
        if form.field == WorkspaceField::Name
          && form.editing
          && key_notation::text_character(key).is_some() =>
      {
        form
          .name
          .push(key_notation::text_character(key).expect("text character matched"));
        context.session.workspace_modal = Some(WorkspaceModal::Form(form));
        Ok(Effects {
          redraw: true,
          ..Effects::default()
        })
      }
      _ => {
        context.session.workspace_modal = Some(WorkspaceModal::Form(form));
        Ok(Effects::default())
      }
    },
    WorkspaceModal::Directory(mut picker) => match key.code {
      crossterm::event::KeyCode::Esc => {
        context.session.workspace_modal = Some(WorkspaceModal::Form(picker.form));
        Ok(Effects {
          redraw: true,
          ..Effects::default()
        })
      }
      crossterm::event::KeyCode::Up => {
        picker.move_highlight(-1);
        context.session.workspace_modal = Some(WorkspaceModal::Directory(picker));
        Ok(Effects {
          redraw: true,
          ..Effects::default()
        })
      }
      crossterm::event::KeyCode::Down => {
        picker.move_highlight(1);
        context.session.workspace_modal = Some(WorkspaceModal::Directory(picker));
        Ok(Effects {
          redraw: true,
          ..Effects::default()
        })
      }
      crossterm::event::KeyCode::Enter => match picker.confirm() {
        Ok(Some(directory)) => {
          let mut form = picker.form;
          form.working_directory = directory;
          form.editing = false;
          context.session.workspace_modal = Some(WorkspaceModal::Form(form));
          Ok(Effects {
            redraw: true,
            ..Effects::default()
          })
        }
        Ok(None) => {
          context.session.workspace_modal = Some(WorkspaceModal::Directory(picker));
          Ok(Effects {
            redraw: true,
            ..Effects::default()
          })
        }
        Err(error) => {
          let last_error_changed = context.session.set_last_error(Some(error.to_string()));
          context.session.workspace_modal = Some(WorkspaceModal::Directory(picker));
          let mut effects = Effects {
            redraw: true,
            ..Effects::default()
          };
          if last_error_changed {
            effects.events.push(last_error_changed_event());
          }
          Ok(effects)
        }
      },
      crossterm::event::KeyCode::Backspace => {
        picker.query.pop();
        picker.highlighted = 0;
        context.session.workspace_modal = Some(WorkspaceModal::Directory(picker));
        Ok(Effects {
          redraw: true,
          ..Effects::default()
        })
      }
      crossterm::event::KeyCode::Char(_) if key_notation::text_character(key).is_some() => {
        picker
          .query
          .push(key_notation::text_character(key).expect("text character matched"));
        picker.highlighted = 0;
        context.session.workspace_modal = Some(WorkspaceModal::Directory(picker));
        Ok(Effects {
          redraw: true,
          ..Effects::default()
        })
      }
      _ => {
        context.session.workspace_modal = Some(WorkspaceModal::Directory(picker));
        Ok(Effects::default())
      }
    },
  }
}

/// Assigns a monotonically increasing request ID and queues a server request.
fn send_request(
  sender: &Sender<ClientMessage>,
  next_id: &mut u64,
  request: ClientRequest,
) -> Result<(), Box<dyn std::error::Error>> {
  send_request_with_id(sender, next_id, request).map(|_| ())
}

fn send_request_with_id(
  sender: &Sender<ClientMessage>,
  next_id: &mut u64,
  request: ClientRequest,
) -> Result<u64, Box<dyn std::error::Error>> {
  let id = *next_id;
  *next_id = next_id.saturating_add(1);
  sender.send(ClientMessage::Request { id, request })?;
  Ok(id)
}

fn send_tracked_request(
  context: &mut ClientContext<'_>,
  effects: &mut Effects,
  request: ClientRequest,
) -> Result<(), Box<dyn std::error::Error>> {
  let request_label = match &request {
    ClientRequest::SelectTab(_) => "select-tab",
    _ => "other",
  };
  let id = send_request_with_id(context.sender, context.next_request_id, request)?;
  context
    .trace
    .mark(&format!("client-request-queued id={id} type={request_label}"));
  effects.awaited_requests.push(id);
  Ok(())
}

/// Delivers queued application events to Lua handlers.
///
/// Handlers may emit more events or runtime commands. The safety limit prevents
/// recursive callbacks from monopolizing the client forever; viewport changes
/// caused by Lua options are sent to the server before command execution
/// continues.
fn dispatch_ui_events(
  effects: Effects,
  context: &mut ClientContext<'_>,
) -> Result<Effects, Box<dyn std::error::Error>> {
  let mut effects = effects;
  let commands = std::mem::take(&mut effects.commands);
  effects.merge(execute_runtime_commands(commands, context)?);
  let mut pending: VecDeque<_> = effects.events.drain(..).collect();
  let mut dispatched = 0;
  while let Some(event) = pending.pop_front() {
    dispatched += 1;
    if dispatched > MAX_CALLBACK_COMMANDS {
      return Err("Lua callback command/event loop exceeded its safety limit".into());
    }
    for (handler_index, callback) in context
      .lua
      .event_handlers(&event.name)
      .into_iter()
      .enumerate()
    {
      traced_lua(
        context.trace,
        "lua.sync_state event callback",
        context.lua.sync_state(&context.session.snapshot_for_lua(
          context.dispatcher.is_leader(),
          context.outer_size.0,
          context.outer_size.1,
        )),
      )?;
      let callback_context =
        format!("lua.event_callback event={} handler={handler_index}", event.name);
      context.trace.mark(&format!("{callback_context} start"));
      let commands = match context.lua.invoke_event_handler(&callback, &event) {
        Ok(commands) => commands,
        Err(error) => {
          context.trace.error(&callback_context, &error);
          return Err(error.into());
        }
      };
      context
        .trace
        .mark(&format!("{callback_context} complete commands={}", commands.len()));
      let options =
        traced_lua(context.trace, "lua.sync_options event callback", context.lua.sync_options())?;
      let pane = ui::pane_size(context.outer_size.0, context.outer_size.1, &options);
      let next_viewport = Viewport {
        rows: pane.0.max(1),
        columns: pane.1.max(1),
      };
      if next_viewport != *context.viewport {
        *context.viewport = next_viewport;
        context.session.resize(next_viewport);
        send_tracked_request(context, &mut effects, ClientRequest::Resize(next_viewport))?;
        effects.redraw = true;
      }
      let mut command_effects = execute_runtime_commands(commands, context)?;
      pending.extend(command_effects.events.drain(..));
      effects.merge(command_effects);
    }
    for (node_id, setter, callback) in context.lua.ui_node_event_handlers(&event.name) {
      traced_lua(
        context.trace,
        "lua.sync_state UI node event callback",
        context.lua.sync_state(&context.session.snapshot_for_lua(
          context.dispatcher.is_leader(),
          context.outer_size.0,
          context.outer_size.1,
        )),
      )?;
      let callback_context =
        format!("lua.ui_node_event_callback event={} node={node_id}", event.name);
      context.trace.mark(&format!("{callback_context} start"));
      let commands = match context
        .lua
        .invoke_ui_node_event_handler(&setter, &callback, &event)
      {
        Ok(commands) => commands,
        Err(error) => {
          context.trace.error(&callback_context, &error);
          return Err(error.into());
        }
      };
      context
        .trace
        .mark(&format!("{callback_context} complete commands={}", commands.len()));
      let options = traced_lua(
        context.trace,
        "lua.sync_options UI node event callback",
        context.lua.sync_options(),
      )?;
      let pane = ui::pane_size(context.outer_size.0, context.outer_size.1, &options);
      let next_viewport = Viewport {
        rows: pane.0.max(1),
        columns: pane.1.max(1),
      };
      if next_viewport != *context.viewport {
        *context.viewport = next_viewport;
        context.session.resize(next_viewport);
        send_tracked_request(context, &mut effects, ClientRequest::Resize(next_viewport))?;
        effects.redraw = true;
      }
      let mut command_effects = execute_runtime_commands(commands, context)?;
      pending.extend(command_effects.events.drain(..));
      effects.merge(command_effects);
    }
  }
  Ok(effects)
}

/// Applies commands emitted by Lua callbacks.
///
/// Local commands update picker/drawer/modal state. Session and tab commands
/// become requests for the server, preserving the server as the authority for
/// session structure.
fn execute_runtime_commands(
  commands: Vec<RuntimeCommand>,
  context: &mut ClientContext<'_>,
) -> Result<Effects, Box<dyn std::error::Error>> {
  let mut effects = Effects::default();
  for command in commands {
    match command {
      RuntimeCommand::Redraw => {
        context.trace.mark("ui-redraw-requested");
        effects.redraw = true;
      }
      RuntimeCommand::OpenSessionPicker => {
        send_tracked_request(context, &mut effects, ClientRequest::ListSessions)?;
      }
      RuntimeCommand::CreateWorkspace => {
        context.session.open_create_workspace()?;
        effects.redraw = true;
      }
      RuntimeCommand::EditWorkspace => {
        context.session.open_edit_workspace()?;
        effects.redraw = true;
      }
      RuntimeCommand::SelectWorkspace(id) => {
        send_tracked_request(context, &mut effects, ClientRequest::SelectWorkspace(id))?;
      }
      RuntimeCommand::CloseWorkspace => {
        send_tracked_request(context, &mut effects, ClientRequest::CloseWorkspace)?;
      }
      RuntimeCommand::Detach => {
        send_tracked_request(context, &mut effects, ClientRequest::Detach)?;
        effects.quit = true;
      }
      RuntimeCommand::KillSession => {
        send_tracked_request(context, &mut effects, ClientRequest::KillSession)?
      }
      RuntimeCommand::SwitchSession(name) => {
        send_tracked_request(context, &mut effects, ClientRequest::SwitchSession(name))?
      }
      RuntimeCommand::CreateSession {
        name,
        working_directory,
        workspace_name,
      } => send_tracked_request(context, &mut effects, ClientRequest::CreateSession {
        name,
        working_directory,
        workspace_name,
      })?,
      RuntimeCommand::StopServer => {
        send_tracked_request(context, &mut effects, ClientRequest::StopServer)?;
        effects.quit = true;
      }
      RuntimeCommand::NewTab => send_tracked_request(context, &mut effects, ClientRequest::NewTab)?,
      RuntimeCommand::CloseTab => {
        send_tracked_request(context, &mut effects, ClientRequest::CloseTab)?
      }
      RuntimeCommand::SelectTab(index) => {
        send_tracked_request(context, &mut effects, ClientRequest::SelectTab(index))?
      }
      RuntimeCommand::ReloadConfig => context.lua.request_config_reload(),
      RuntimeCommand::PreAttachServer(_) => {
        return Err("PreAttach server commands cannot run after Client attachment".into());
      }
    }
  }
  Ok(effects)
}

fn activate_reloaded_config(
  candidate: lua::AppConfig,
  config: &mut lua::AppConfig,
  context: ConfigReloadContext<'_>,
) -> Result<Effects, Box<dyn std::error::Error>> {
  let ConfigReloadContext {
    session,
    outer_size,
    viewport,
    dispatcher,
    sender,
    next_request_id,
    trace,
  } = context;
  let options = traced_lua(trace, "lua.sync_options config reload", candidate.lua.sync_options())?;
  let was_leader = dispatcher.is_leader();
  execute!(io::stdout(), candidate.cursor_shape.terminal_style())?;
  *dispatcher =
    KeyDispatcher::new(candidate.prefix_key, candidate.sequence_timeout, candidate.keymap.clone());
  *config = candidate;
  session.which_key_options = options.which;

  let pane = ui::pane_size(outer_size.0, outer_size.1, &options);
  let next_viewport = Viewport {
    rows: pane.0.max(1),
    columns: pane.1.max(1),
  };
  if next_viewport != *viewport {
    *viewport = next_viewport;
    session.resize(next_viewport);
    send_request(sender, next_request_id, ClientRequest::Resize(next_viewport))?;
  }

  let mut events = Vec::new();
  if was_leader {
    events.push(UiEvent {
      name: "LeaderModeChanged".to_owned(),
      active: Some(false),
      ..UiEvent::default()
    });
  }
  events.push(UiEvent {
    name: "ConfigLoaded".to_owned(),
    ..UiEvent::default()
  });
  dispatch_ui_events(
    Effects {
      redraw: true,
      events,
      ..Effects::default()
    },
    &mut ClientContext {
      session,
      outer_size,
      viewport,
      dispatcher,
      sender,
      next_request_id,
      lua: &config.lua,
      trace,
    },
  )
}

fn traced_lua<T>(trace: &Trace, context: &str, result: mlua::Result<T>) -> mlua::Result<T> {
  result.inspect_err(|error| {
    trace.error(context, error);
  })
}

#[cfg(test)]
mod tests {
  use std::time::Duration;

  use zmux::protocol::{
    ClientMessage,
    ClientRequest,
    ServerMessage,
    SessionSnapshot,
    TabSnapshot,
    TerminalSnapshot,
    Viewport,
    WorkspaceSnapshot,
  };

  use super::{
    ClientContext,
    ClientSession,
    DirectoryPicker,
    Effects,
    TerminalView,
    WorkspaceDialog,
    WorkspaceDialogMode,
    WorkspaceField,
    WorkspaceModal,
    client_ready_events,
    diff_session_state,
    dispatch_ui_events,
    execute_runtime_commands,
    handle_input,
    handle_server_message,
    initial_session_events,
    process_pre_attach_commands,
  };
  use crate::{
    input::{
      KeyDispatcher,
      KeyMap,
      key_notation::normalize_prefix_key,
    },
    lua::{
      self,
      LaunchState,
      RuntimeCommand,
    },
  };

  #[test]
  fn startup_load_events_report_config_before_client_loaded() {
    assert_eq!(
      client_ready_events()
        .into_iter()
        .map(|event| event.name)
        .collect::<Vec<_>>(),
      vec!["ConfigLoaded", "ClientLoaded"]
    );
  }

  #[test]
  fn initial_session_events_report_active_context_changes() {
    let snapshot = SessionSnapshot {
      number: "1".to_owned(),
      workspaces: vec![WorkspaceSnapshot {
        id: 7,
        name: "work".to_owned(),
        explicit_name: None,
        working_directory: std::path::PathBuf::from("/work"),
        tabs: Vec::new(),
        active_tab_id: 0,
      }],
      active_workspace_id: 7,
    };

    let created_names: Vec<String> = initial_session_events(&snapshot, true)
      .into_iter()
      .map(|event| event.name)
      .collect();
    assert!(created_names.contains(&"SessionCreated".to_owned()));
    assert!(created_names.contains(&"SessionChanged".to_owned()));
    assert!(created_names.contains(&"WorkspaceChanged".to_owned()));

    let attached_names: Vec<String> = initial_session_events(&snapshot, false)
      .into_iter()
      .map(|event| event.name)
      .collect();
    assert!(attached_names.contains(&"SessionChanged".to_owned()));
    assert!(attached_names.contains(&"WorkspaceChanged".to_owned()));
  }

  #[test]
  fn state_diff_reports_session_and_active_workspace_id_changes() {
    let snapshot = |number: &str, workspace_id| SessionSnapshot {
      number: number.to_owned(),
      workspaces: vec![WorkspaceSnapshot {
        id: workspace_id,
        name: "work".to_owned(),
        explicit_name: None,
        working_directory: std::path::PathBuf::from("/work"),
        tabs: Vec::new(),
        active_tab_id: 0,
      }],
      active_workspace_id: workspace_id,
    };

    let session_changed = diff_session_state(&snapshot("1", 7), &snapshot("2", 8));
    let session_change_names: Vec<&str> = session_changed
      .iter()
      .map(|event| event.name.as_str())
      .collect();
    assert!(session_change_names.contains(&"SessionChanged"));
    assert!(session_change_names.contains(&"WorkspaceChanged"));

    let same_workspace_id = diff_session_state(&snapshot("1", 7), &snapshot("2", 7));
    let same_id_names: Vec<&str> = same_workspace_id
      .iter()
      .map(|event| event.name.as_str())
      .collect();
    assert!(same_id_names.contains(&"SessionChanged"));
    assert!(!same_id_names.contains(&"WorkspaceChanged"));
  }

  #[test]
  fn manual_reload_commands_set_a_client_reload_request() {
    let config = lua::load_config("").expect("default config");
    let snapshot = SessionSnapshot {
      number: "1".to_owned(),
      workspaces: Vec::new(),
      active_workspace_id: 0,
    };
    let mut session = ClientSession::new(snapshot, Vec::new(), Viewport {
      rows: 24,
      columns: 80,
    });
    let mut outer_size = (80, 24);
    let mut viewport = Viewport {
      rows: 24,
      columns: 80,
    };
    let mut dispatcher = KeyDispatcher::new(
      normalize_prefix_key("<C-Space>").expect("prefix"),
      std::time::Duration::from_millis(700),
      KeyMap::default(),
    );
    let (sender, _) = std::sync::mpsc::channel();
    let mut next_request_id = 1;
    let trace = crate::trace::Trace::from_environment();
    let mut context = ClientContext {
      session: &mut session,
      outer_size: &mut outer_size,
      viewport: &mut viewport,
      dispatcher: &mut dispatcher,
      sender: &sender,
      next_request_id: &mut next_request_id,
      lua: &config.lua,
      trace: &trace,
    };

    execute_runtime_commands(vec![RuntimeCommand::ReloadConfig], &mut context)
      .expect("execute manual reload command");

    assert!(config.lua.take_config_reload_request());
    assert!(!config.lua.take_config_reload_request());
  }

  #[test]
  fn last_error_changes_emit_targeted_ui_events() {
    let snapshot = SessionSnapshot {
      number: "1".to_owned(),
      workspaces: Vec::new(),
      active_workspace_id: 0,
    };
    let mut session = ClientSession::new(snapshot, Vec::new(), Viewport {
      rows: 24,
      columns: 80,
    });

    let failed = handle_server_message(
      ServerMessage::Reply {
        id: 1,
        result: Err("command failed".to_owned()),
      },
      &mut session,
    );
    assert_eq!(
      failed
        .events
        .iter()
        .map(|event| event.name.as_str())
        .collect::<Vec<_>>(),
      vec!["LastErrorChanged"]
    );

    let repeated = handle_server_message(
      ServerMessage::Reply {
        id: 2,
        result: Err("command failed".to_owned()),
      },
      &mut session,
    );
    assert!(repeated.events.is_empty(), "unchanged errors should not emit events");

    let cleared = handle_server_message(
      ServerMessage::Reply {
        id: 3,
        result: Ok(()),
      },
      &mut session,
    );
    assert_eq!(
      cleared
        .events
        .iter()
        .map(|event| event.name.as_str())
        .collect::<Vec<_>>(),
      vec!["LastErrorChanged"]
    );
  }

  // Developer approved: do not remove.
  #[test]
  fn pre_attach_runs_handlers_and_returns_commands_for_client_initialization() {
    let config = lua::load_config_with_context(
      r#"
            cmd.event.on("PreAttach", function()
                assert(args[1] == "attach")
                launch.session = "replacement"
                cmd.tab.create()
            end)
            "#,
      &["attach".to_owned(), "original".to_owned()],
      LaunchState {
        command: "attach".to_owned(),
        session_name: Some("original".to_owned()),
        create_if_missing: false,
        fail_if_exists: false,
        require_session: true,
        working_directory: "/work".into(),
      },
    )
    .expect("startup config");
    let callback = config.lua.event_handlers("PreAttach").remove(0);
    let commands = config
      .lua
      .invoke_event_handler(&callback, &lua::AppEvent {
        name: "PreAttach".to_owned(),
        ..lua::AppEvent::default()
      })
      .expect("invoke PreAttach hook");
    let launch = config.lua.launch_state().expect("resolved launch state");

    assert_eq!(launch.session_name.as_deref(), Some("replacement"));
    assert_eq!(commands, vec![RuntimeCommand::NewTab]);
  }

  // Developer approved: do not remove.
  #[test]
  fn pre_attach_handlers_run_in_registration_order() {
    let config = lua::load_config_with_context(
      r#"
            cmd.event.on("PreAttach", function()
                launch.session = "alpha"
            end, { await = true })
            cmd.event.on("PreAttach", function()
                assert(launch.session == "alpha")
                cmd.tab.create()
            end)
            "#,
      &["new".to_owned()],
      LaunchState {
        command: "new".to_owned(),
        session_name: None,
        create_if_missing: true,
        fail_if_exists: false,
        require_session: false,
        working_directory: "/work".into(),
      },
    )
    .expect("awaited startup config");
    let callbacks = config.lua.event_handlers("PreAttach");
    let first = config
      .lua
      .invoke_event_handler(&callbacks[0], &lua::AppEvent {
        name: "PreAttach".to_owned(),
        ..lua::AppEvent::default()
      })
      .expect("run first PreAttach hook");
    let second = config
      .lua
      .invoke_event_handler(&callbacks[1], &lua::AppEvent {
        name: "PreAttach".to_owned(),
        ..lua::AppEvent::default()
      })
      .expect("run second PreAttach hook");
    let launch = config.lua.launch_state().expect("resolved launch state");

    assert!(first.is_empty());
    assert_eq!(launch.session_name.as_deref(), Some("alpha"));
    assert_eq!(second, vec![RuntimeCommand::NewTab]);
  }

  // Developer approved: do not remove.
  #[test]
  fn lua_event_commands_wait_for_callback_completion() {
    let config = lua::load_config(
      r#"
            cmd.event.on("TabSelected", function(event)
                cmd.tab.next()
                if event.index == 1 then
                    error("expected callback failure")
                end
            end)
            "#,
    )
    .expect("event callback config");
    let snapshot = SessionSnapshot {
      number: "9".to_owned(),
      workspaces: vec![WorkspaceSnapshot {
        id: 4,
        name: "project".to_owned(),
        explicit_name: None,
        working_directory: "/work/project".into(),
        tabs: vec![
          TabSnapshot {
            id: 20,
            name: "1".to_owned(),
            title: "shell-one".to_owned(),
            exit_code: None,
          },
          TabSnapshot {
            id: 21,
            name: "2".to_owned(),
            title: "shell-two".to_owned(),
            exit_code: None,
          },
        ],
        active_tab_id: 20,
      }],
      active_workspace_id: 4,
    };
    let viewport = Viewport {
      rows: 24,
      columns: 80,
    };
    let mut session = ClientSession::new(snapshot, Vec::new(), viewport);
    let mut outer_size = (80, 24);
    let mut viewport = viewport;
    let mut dispatcher = KeyDispatcher::new(
      normalize_prefix_key("<C-Space>").expect("prefix key"),
      std::time::Duration::from_millis(700),
      KeyMap::default(),
    );
    let (sender, receiver) = std::sync::mpsc::channel();
    let mut next_request_id = 1;
    let trace = crate::trace::Trace::from_environment();
    let mut context = ClientContext {
      session: &mut session,
      outer_size: &mut outer_size,
      viewport: &mut viewport,
      dispatcher: &mut dispatcher,
      sender: &sender,
      next_request_id: &mut next_request_id,
      lua: &config.lua,
      trace: &trace,
    };

    dispatch_ui_events(
      Effects {
        events: vec![lua::AppEvent {
          name: "TabSelected".to_owned(),
          index: Some(2),
          ..lua::AppEvent::default()
        }],
        ..Effects::default()
      },
      &mut context,
    )
    .expect("successful callback dispatch");
    let requests = receiver.try_iter().collect::<Vec<_>>();
    assert!(
      requests
        .iter()
        .any(|message| matches!(message, ClientMessage::Request {
          request: ClientRequest::SelectTab(2),
          ..
        }))
    );

    let error = match dispatch_ui_events(
      Effects {
        events: vec![lua::AppEvent {
          name: "TabSelected".to_owned(),
          index: Some(1),
          ..lua::AppEvent::default()
        }],
        ..Effects::default()
      },
      &mut context,
    ) {
      Ok(_) => panic!("failed callback should abort event dispatch"),
      Err(error) => error,
    };
    assert!(error.to_string().contains("expected callback failure"));
    assert!(matches!(receiver.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)));
  }

  #[test]
  fn shifted_grave_reaches_the_server_as_tilde_input() {
    use crossterm::event::{
      Event,
      KeyCode,
      KeyEvent,
      KeyModifiers,
    };

    let config = lua::load_config("").expect("default key configuration");
    let viewport = Viewport {
      rows: 24,
      columns: 80,
    };
    let snapshot = SessionSnapshot {
      number: "1".to_owned(),
      workspaces: Vec::new(),
      active_workspace_id: 0,
    };
    let mut session = ClientSession::new(snapshot, Vec::new(), viewport);
    let mut outer_size = (80, 24);
    let mut viewport = viewport;
    let mut dispatcher =
      KeyDispatcher::new(config.prefix_key, config.sequence_timeout, config.keymap.clone());
    let (sender, receiver) = std::sync::mpsc::channel();
    let mut next_request_id = 1;
    let trace = crate::trace::Trace::from_environment();
    let mut context = ClientContext {
      session: &mut session,
      outer_size: &mut outer_size,
      viewport: &mut viewport,
      dispatcher: &mut dispatcher,
      sender: &sender,
      next_request_id: &mut next_request_id,
      lua: &config.lua,
      trace: &trace,
    };

    handle_input(Event::Key(KeyEvent::new(KeyCode::Char('`'), KeyModifiers::SHIFT)), &mut context)
      .expect("forward Shift+backtick");

    assert!(matches!(
      receiver.try_recv(),
      Ok(ClientMessage::Request {
        request: ClientRequest::Input(bytes),
        ..
      }) if bytes == b"~"
    ));
  }

  #[test]
  fn every_ascii_key_and_modifier_mask_reaches_the_server_with_exact_bytes() {
    use crossterm::event::{
      Event,
      KeyCode,
      KeyEvent,
      KeyModifiers,
    };

    let config = lua::load_config("").expect("default key configuration");
    let viewport = Viewport {
      rows: 24,
      columns: 80,
    };
    let snapshot = SessionSnapshot {
      number: "1".to_owned(),
      workspaces: Vec::new(),
      active_workspace_id: 0,
    };
    let mut session = ClientSession::new(snapshot, Vec::new(), viewport);
    let mut outer_size = (80, 24);
    let mut viewport = viewport;
    let mut dispatcher = KeyDispatcher::new(
      crate::input::key_notation::normalize_prefix_key("<F12>").expect("prefix key"),
      std::time::Duration::ZERO,
      crate::input::KeyMap::default(),
    );
    let (sender, receiver) = std::sync::mpsc::channel();
    let mut next_request_id = 1;
    let trace = crate::trace::Trace::from_environment();
    let mut context = ClientContext {
      session: &mut session,
      outer_size: &mut outer_size,
      viewport: &mut viewport,
      dispatcher: &mut dispatcher,
      sender: &sender,
      next_request_id: &mut next_request_id,
      lua: &config.lua,
      trace: &trace,
    };
    let unsupported_modifiers = KeyModifiers::SUPER | KeyModifiers::HYPER | KeyModifiers::META;

    for codepoint in 0..=0x7f {
      let character = char::from(codepoint);
      for modifier_bits in 0..=KeyModifiers::all().bits() {
        let event =
          KeyEvent::new(KeyCode::Char(character), KeyModifiers::from_bits_retain(modifier_bits));
        let expected = if event.modifiers.intersects(unsupported_modifiers) {
          None
        } else {
          crate::input::key_notation::encode_key(event)
        };
        handle_input(Event::Key(event), &mut context).expect("dispatch terminal input");
        match expected {
          Some(expected) => {
            let Ok(ClientMessage::Request {
              request: ClientRequest::Input(actual),
              ..
            }) = receiver.try_recv()
            else {
              panic!("{event:?} should reach the server as PTY input");
            };
            assert_eq!(actual, expected, "server input bytes for {event:?}");
          }
          None => assert!(
            matches!(receiver.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)),
            "unsupported input {event:?} must not reach the server"
          ),
        }
      }
    }

    for character in ['é', '界', '🦀'] {
      let event = KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE);
      handle_input(Event::Key(event), &mut context).expect("dispatch Unicode input");
      assert!(matches!(
        receiver.try_recv(),
        Ok(ClientMessage::Request {
          request: ClientRequest::Input(bytes),
          ..
        }) if bytes == character.to_string().as_bytes()
      ));
    }
  }

  #[test]
  fn workspace_name_entry_converts_shifted_punctuation_to_the_typed_character() {
    use crossterm::event::{
      Event,
      KeyCode,
      KeyEvent,
      KeyModifiers,
    };

    let config = lua::load_config("").expect("default key configuration");
    let viewport = Viewport {
      rows: 24,
      columns: 80,
    };
    let mut session = ClientSession::new(
      SessionSnapshot {
        number: "1".to_owned(),
        workspaces: Vec::new(),
        active_workspace_id: 0,
      },
      Vec::new(),
      viewport,
    );
    session.workspace_modal = Some(WorkspaceModal::Form(WorkspaceDialog {
      mode: WorkspaceDialogMode::Create,
      working_directory: ".".into(),
      name: String::new(),
      field: WorkspaceField::Name,
      editing: true,
    }));
    let mut outer_size = (80, 24);
    let mut viewport = viewport;
    let mut dispatcher = KeyDispatcher::new(
      normalize_prefix_key("<F12>").expect("prefix key"),
      std::time::Duration::ZERO,
      KeyMap::default(),
    );
    let (sender, _receiver) = std::sync::mpsc::channel();
    let mut next_request_id = 1;
    let trace = crate::trace::Trace::from_environment();
    let mut context = ClientContext {
      session: &mut session,
      outer_size: &mut outer_size,
      viewport: &mut viewport,
      dispatcher: &mut dispatcher,
      sender: &sender,
      next_request_id: &mut next_request_id,
      lua: &config.lua,
      trace: &trace,
    };

    handle_input(Event::Key(KeyEvent::new(KeyCode::Char('-'), KeyModifiers::SHIFT)), &mut context)
      .expect("type underscore in workspace name");
    handle_input(Event::Key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE)), &mut context)
      .expect("type e in workspace name");

    assert!(matches!(
      &context.session.workspace_modal,
      Some(WorkspaceModal::Form(WorkspaceDialog { name, .. })) if name == "_e"
    ));
  }

  #[test]
  fn focused_drawer_routes_direct_keys_then_global_leader_without_pty_fallback() {
    use crossterm::event::{
      Event,
      KeyCode,
      KeyEvent,
      KeyModifiers,
    };

    let config = lua::load_config(
      r#"
        cmd.key.bind("a", function() cmd.tab.next() end)
        local label = cmd.ui.text({ text = "Idle" })
        local drawer = cmd.ui.create({
          type = "drawer",
          content = cmd.ui.column({ label }),
          on_focus = function() end,
          on_blur = function() cmd.tab.close() end,
          keys = {
            { key = "x", action = function(_, key)
              assert(key.key == "x")
              label.set("text", "Changed")
            end },
            { key = "a", action = function() cmd.tab.close() end },
            { key = "n", action = function() end },
          },
        })
        drawer.show()
        drawer.focus()
      "#,
    )
    .expect("valid UI keymap config");
    let viewport = Viewport {
      rows: 24,
      columns: 80,
    };
    let snapshot = SessionSnapshot {
      number: "1".to_owned(),
      workspaces: vec![WorkspaceSnapshot {
        id: 1,
        name: "main".to_owned(),
        explicit_name: None,
        working_directory: std::path::PathBuf::from("."),
        tabs: vec![
          TabSnapshot {
            id: 1,
            name: "1".to_owned(),
            title: "first".to_owned(),
            exit_code: None,
          },
          TabSnapshot {
            id: 2,
            name: "2".to_owned(),
            title: "second".to_owned(),
            exit_code: None,
          },
        ],
        active_tab_id: 1,
      }],
      active_workspace_id: 1,
    };
    let mut session = ClientSession::new(snapshot, Vec::new(), viewport);
    let mut outer_size = (80, 24);
    let mut viewport = viewport;
    let mut dispatcher =
      KeyDispatcher::new(config.prefix_key, config.sequence_timeout, config.keymap.clone());
    let (sender, receiver) = std::sync::mpsc::channel();
    let mut next_request_id = 1;
    let trace = crate::trace::Trace::from_environment();
    let mut context = ClientContext {
      session: &mut session,
      outer_size: &mut outer_size,
      viewport: &mut viewport,
      dispatcher: &mut dispatcher,
      sender: &sender,
      next_request_id: &mut next_request_id,
      lua: &config.lua,
      trace: &trace,
    };

    let direct =
      handle_input(Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)), &mut context)
        .expect("dispatch direct Drawer binding");
    assert!(direct.redraw);
    let no_op =
      handle_input(Event::Key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE)), &mut context)
        .expect("consume no-op direct mapping");
    assert!(!no_op.redraw);
    let unmatched =
      handle_input(Event::Key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE)), &mut context)
        .expect("swallow unmatched focused key");
    assert!(!unmatched.redraw);
    assert!(receiver.try_iter().next().is_none(), "focused keys never reach the PTY");

    handle_input(
      Event::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL)),
      &mut context,
    )
    .expect("enter global leader mode");
    config
      .lua
      .sync_state(&context.session.snapshot_for_lua(false, 80, 24))
      .expect("sync initial state");
    handle_input(Event::Key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE)), &mut context)
      .expect("main leader binding takes precedence");
    let requests = receiver.try_iter().collect::<Vec<_>>();
    assert_eq!(requests.len(), 1);
    assert!(matches!(requests[0], ClientMessage::Request {
      request: ClientRequest::SelectTab(2),
      ..
    }));

    let escape =
      handle_input(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)), &mut context)
        .expect("Escape blurs focused Drawer");
    assert!(escape.redraw);
    assert!(context.lua.focused_ui().is_none());
    assert!(matches!(
      receiver.try_recv(),
      Ok(ClientMessage::Request {
        request: ClientRequest::CloseTab,
        ..
      })
    ));
  }

  #[test]
  fn focused_modal_captures_keys_and_escape_dismisses_it() {
    use crossterm::event::{
      Event,
      KeyCode,
      KeyEvent,
      KeyModifiers,
    };

    let config = lua::load_config(
      r#"
        cmd.key.bind("a", function() cmd.tab.next() end)
        local content = cmd.ui.text({ text = "Dialog" })
        local modal = cmd.ui.create({ type = "modal", content = content })
        modal.show()
      "#,
    )
    .expect("valid modal config");
    let viewport = Viewport {
      rows: 24,
      columns: 80,
    };
    let snapshot = SessionSnapshot {
      number: "1".to_owned(),
      workspaces: vec![WorkspaceSnapshot {
        id: 1,
        name: "main".to_owned(),
        explicit_name: None,
        working_directory: std::path::PathBuf::from("."),
        tabs: vec![
          TabSnapshot {
            id: 1,
            name: "1".to_owned(),
            title: "first".to_owned(),
            exit_code: None,
          },
          TabSnapshot {
            id: 2,
            name: "2".to_owned(),
            title: "second".to_owned(),
            exit_code: None,
          },
        ],
        active_tab_id: 1,
      }],
      active_workspace_id: 1,
    };
    let mut session = ClientSession::new(snapshot, Vec::new(), viewport);
    let mut outer_size = (80, 24);
    let mut viewport = viewport;
    let mut dispatcher =
      KeyDispatcher::new(config.prefix_key, config.sequence_timeout, config.keymap.clone());
    let (sender, receiver) = std::sync::mpsc::channel();
    let mut next_request_id = 1;
    let trace = crate::trace::Trace::from_environment();
    let mut context = ClientContext {
      session: &mut session,
      outer_size: &mut outer_size,
      viewport: &mut viewport,
      dispatcher: &mut dispatcher,
      sender: &sender,
      next_request_id: &mut next_request_id,
      lua: &config.lua,
      trace: &trace,
    };

    config
      .lua
      .sync_state(&context.session.snapshot_for_lua(false, 80, 24))
      .expect("sync initial state");
    handle_input(Event::Key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE)), &mut context)
      .expect("modal captures global binding key");
    assert!(!context.dispatcher.is_leader());
    assert!(
      receiver.try_iter().next().is_none(),
      "modal keys must not reach global bindings or PTY"
    );

    handle_input(
      Event::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL)),
      &mut context,
    )
    .expect("Leader bypasses the focused modal");
    assert!(context.dispatcher.is_leader());
    handle_input(Event::Key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE)), &mut context)
      .expect("Leader sequence bypasses the focused modal");
    assert!(!context.dispatcher.is_leader());
    assert!(matches!(
      receiver.try_recv(),
      Ok(ClientMessage::Request {
        request: ClientRequest::SelectTab(2),
        ..
      })
    ));

    let escape =
      handle_input(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)), &mut context)
        .expect("Escape dismisses modal");
    assert!(escape.redraw);
    assert!(context.lua.focused_ui().is_none());
    assert!(receiver.try_iter().next().is_none());
  }

  #[test]
  fn pre_attach_server_commands_mutate_the_target_before_client_attachment() {
    use std::thread;

    use zmux::transport::Endpoint;

    let endpoint =
      Endpoint::try_new(Some(&format!("pre-attach-server-test-{}", std::process::id())))
        .expect("test endpoint");
    let server_endpoint = endpoint.clone();
    let server = thread::spawn(move || crate::server::run(server_endpoint).expect("server loop"));
    let mut connected = false;
    for _ in 0..100 {
      if let Ok(stream) = zmux::transport::connect(&endpoint) {
        drop(stream);
        connected = true;
        break;
      }
      thread::sleep(Duration::from_millis(10));
    }
    assert!(connected, "server listener becomes ready");

    crate::headless::run(
      endpoint.clone(),
      crate::headless::ScriptInput::Source("cmd.session.create('project')".to_owned()),
      &[],
      std::env::current_dir().expect("current directory"),
    )
    .expect("create server Session before Client attachment");

    let config = lua::load_config_with_context(
      r#"
        cmd.event.on("PreAttach", function()
          cmd.pre_attach.workspace.create("/tmp", "review")
          cmd.pre_attach.tab.create("project:review", "shell")
        end)
      "#,
      &[],
      LaunchState {
        command: "attach".to_owned(),
        session_name: Some("project".to_owned()),
        create_if_missing: false,
        fail_if_exists: false,
        require_session: true,
        working_directory: std::env::current_dir().expect("current directory"),
      },
    )
    .expect("PreAttach server mutation config");
    let callback = config.lua.event_handlers("PreAttach").remove(0);
    let commands = config
      .lua
      .invoke_event_handler(&callback, &lua::AppEvent {
        name: "PreAttach".to_owned(),
        ..lua::AppEvent::default()
      })
      .expect("queue PreAttach requests");
    let mut deferred = Vec::new();
    process_pre_attach_commands(&endpoint, &config, commands, &mut deferred)
      .expect("apply PreAttach server requests");
    assert!(deferred.is_empty());

    let workspaces = crate::headless::list_workspaces(&endpoint, "project".to_owned())
      .expect("read pre-attached Workspaces");
    assert!(
      workspaces
        .iter()
        .any(|workspace| workspace.name == "review")
    );
    crate::headless::run(
      endpoint.clone(),
      crate::headless::ScriptInput::Source(
        "cmd.tab.list('project:review', function(tabs) assert(#tabs == 2) end)".to_owned(),
      ),
      &[],
      std::env::current_dir().expect("current directory"),
    )
    .expect("read pre-attached Tabs");
    crate::headless::run(
      endpoint,
      crate::headless::ScriptInput::Source("cmd.server.stop()".to_owned()),
      &[],
      std::env::current_dir().expect("current directory"),
    )
    .expect("stop test Server");
    server.join().expect("Server stops cleanly");
  }

  #[test]
  fn paste_routes_to_focused_ui_or_pty_and_is_swallowed_during_leader_mode() {
    use crossterm::event::{
      Event,
      KeyCode,
      KeyEvent,
      KeyModifiers,
    };

    let config = lua::load_config(
      r#"
        cmd.key.bind("a", function() cmd.tab.next() end)
        local status = cmd.ui.text({ text = "Idle" })
        local drawer = cmd.ui.create({
          type = "drawer",
          content = status,
          on_paste = function(element, text)
            status.set("text", text)
            element.blur()
          end,
        })
        drawer.focus()
      "#,
    )
    .expect("config with paste callback");
    let viewport = Viewport {
      rows: 24,
      columns: 80,
    };
    let snapshot = SessionSnapshot {
      number: "1".to_owned(),
      workspaces: vec![WorkspaceSnapshot {
        id: 1,
        name: "main".to_owned(),
        explicit_name: None,
        working_directory: std::path::PathBuf::from("."),
        tabs: vec![
          TabSnapshot {
            id: 1,
            name: "1".to_owned(),
            title: "shell".to_owned(),
            exit_code: None,
          },
          TabSnapshot {
            id: 2,
            name: "2".to_owned(),
            title: "shell-two".to_owned(),
            exit_code: None,
          },
        ],
        active_tab_id: 1,
      }],
      active_workspace_id: 1,
    };
    let terminal = TerminalSnapshot {
      tab_id: 1,
      rows: 24,
      columns: 80,
      bytes: Vec::new(),
      title: "shell".to_owned(),
      exit_code: None,
    };
    let mut session = ClientSession::new(snapshot, vec![terminal], viewport);
    let mut outer_size = (80, 24);
    let mut viewport = viewport;
    let mut dispatcher =
      KeyDispatcher::new(config.prefix_key, config.sequence_timeout, config.keymap.clone());
    let (sender, receiver) = std::sync::mpsc::channel();
    let mut next_request_id = 1;
    let trace = crate::trace::Trace::from_environment();
    let mut context = ClientContext {
      session: &mut session,
      outer_size: &mut outer_size,
      viewport: &mut viewport,
      dispatcher: &mut dispatcher,
      sender: &sender,
      next_request_id: &mut next_request_id,
      lua: &config.lua,
      trace: &trace,
    };

    config
      .lua
      .sync_state(&context.session.snapshot_for_lua(false, 80, 24))
      .expect("sync initial state");
    handle_input(Event::Paste("ui paste".to_owned()), &mut context)
      .expect("route paste to focused UI");
    assert!(context.lua.focused_ui().is_none());
    handle_input(Event::Paste("pty paste".to_owned()), &mut context).expect("route paste to PTY");
    assert!(matches!(
      receiver.try_recv(),
      Ok(ClientMessage::Request {
        request: ClientRequest::Input(bytes),
        ..
      }) if bytes == b"pty paste"
    ));

    handle_input(
      Event::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL)),
      &mut context,
    )
    .expect("enter leader mode");
    handle_input(Event::Paste("discard me".to_owned()), &mut context)
      .expect("swallow paste during leader mode");
    assert!(receiver.try_recv().is_err());
    handle_input(Event::Key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE)), &mut context)
      .expect("dispatch the following leader key");
    assert!(matches!(
      receiver.try_recv(),
      Ok(ClientMessage::Request {
        request: ClientRequest::SelectTab(2),
        ..
      })
    ));
  }

  #[test]
  fn selection_snapshot_retains_existing_terminal_parsers_and_removes_closed_tabs() {
    let snapshot = |active_tab_id| SessionSnapshot {
      number: "1".to_owned(),
      workspaces: vec![WorkspaceSnapshot {
        id: 1,
        name: "main".to_owned(),
        explicit_name: None,
        working_directory: std::path::PathBuf::from("."),
        tabs: vec![
          TabSnapshot {
            id: 1,
            name: "1".to_owned(),
            title: "first".to_owned(),
            exit_code: None,
          },
          TabSnapshot {
            id: 2,
            name: "2".to_owned(),
            title: "second".to_owned(),
            exit_code: None,
          },
        ],
        active_tab_id,
      }],
      active_workspace_id: 1,
    };
    let terminal = |tab_id| TerminalSnapshot {
      tab_id,
      rows: 24,
      columns: 80,
      bytes: Vec::new(),
      title: format!("terminal {tab_id}"),
      exit_code: None,
    };
    let mut session = ClientSession::new(snapshot(2), vec![terminal(1), terminal(2)], Viewport {
      rows: 24,
      columns: 80,
    });

    session.set_snapshot(snapshot(1), Vec::new());

    assert!(session.terminals.contains_key(&1));
    assert!(session.terminals.contains_key(&2));
    assert_eq!(session.active_tab().expect("active Tab").id, 1);

    let mut closed_tab = snapshot(1);
    closed_tab.workspaces[0].tabs.pop();
    session.set_snapshot(closed_tab, Vec::new());
    assert!(session.terminals.contains_key(&1));
    assert!(!session.terminals.contains_key(&2));
  }

  // Developer approved: do not remove.
  #[test]
  fn terminal_parser_uses_shared_pty_geometry_not_client_viewport() {
    let view = TerminalView::from_snapshot(TerminalSnapshot {
      tab_id: 1,
      rows: 40,
      columns: 120,
      bytes: Vec::new(),
      title: "shell".to_owned(),
      exit_code: None,
    });

    assert_eq!(view.emulator.size(), (40, 120));
  }

  // Developer approved: do not remove.
  #[test]
  fn directory_selector_fuzzily_finds_and_chooses_child_directories() {
    let root = std::env::temp_dir().join(format!("zmux-picker-test-{}", std::process::id()));
    let child = root.join("beta");
    std::fs::create_dir_all(&child).expect("create picker test directory");
    let form = WorkspaceDialog {
      mode: WorkspaceDialogMode::Create,
      working_directory: root.clone(),
      name: String::new(),
      field: WorkspaceField::Directory,
      editing: false,
    };
    let mut picker = DirectoryPicker::new(form).expect("open directory picker");
    picker.query = "bt".to_owned();
    picker.highlighted = 0;

    assert_eq!(picker.visible_indices().len(), 1);
    assert!(picker.confirm().expect("navigate into child").is_none());
    assert_eq!(picker.directory, child);
    assert_eq!(picker.confirm().expect("choose current directory"), Some(child));

    std::fs::remove_dir_all(root).expect("remove picker test directory");
  }
}
