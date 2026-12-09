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

// Progressive keyboard enhancement (Kitty protocol) has no legacy Windows
// API equivalent: on Windows crossterm's Push/Pop commands unconditionally
// fail with `Unsupported`, so they are only requested elsewhere.
#[cfg(not(windows))]
use crossterm::event::{
  KeyboardEnhancementFlags,
  PopKeyboardEnhancementFlags,
  PushKeyboardEnhancementFlags,
};
use crossterm::{
  cursor::{
    SetCursorStyle,
    Show,
  },
  event::{
    self,
    DisableBracketedPaste,
    DisableMouseCapture,
    EnableBracketedPaste,
    EnableMouseCapture,
    Event,
    KeyCode,
    KeyEventKind,
    MouseButton,
    MouseEvent,
    MouseEventKind,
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
    ClientHello,
    ClientMessage,
    ClientRequest,
    HeadlessSession,
    ServerMessage,
    SessionSnapshot,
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

use super::{
  config_reload::ConfigReloader,
  osc52_input::{
    self,
    Osc52Reply,
  },
};
use crate::{
  clipboard::{
    ClipboardMode,
    GetClipboardMode,
    Osc52Clipboard,
    write_clipboard,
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
  terminal_emulator::{
    MouseActivity,
    MouseReport,
    TerminalEmulator,
    TerminalSelection,
  },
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
  trace.operation("client", "starting");
  trace.mark("client-start");
  let osc52_advertised = config.set_clipboard.forwards_osc52() || config.get_clipboard.enabled();
  // Splice stdin through a pty so OSC 52 clipboard-read replies from the
  // outer terminal can be observed (crossterm has no event for them). On
  // failure, reads degrade to the cache fallback.
  let (osc52_sender, osc52_receiver) = mpsc::channel::<Osc52Reply>();
  // Held until the Client exits: restoring the real tty's termios must
  // happen after the TUI guard has torn the terminal down.
  let osc52_splice = if config.get_clipboard.allows_request() {
    match osc52_input::install(osc52_sender) {
      Ok(splice) => Some(splice),
      Err(error) => {
        trace.error("client.osc52_input_splice", &error);
        None
      }
    }
  } else {
    None
  };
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
  config.lua.set_server_endpoint(Some(endpoint.clone()));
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
    osc52_advertised,
  )
  .inspect_err(|error| {
    trace.error("client.connect", error.as_ref());
  })?;
  trace.operation(
    "client",
    &format!("attached client_id={} session={}", connection.client_id, connection.session.number),
  );
  let stream = Arc::new(connection.stream);
  let (event_sender, receiver) = mpsc::channel();
  spawn_osc52_forwarder(osc52_receiver, event_sender.clone(), trace.clone())?;
  spawn_server_reader(Arc::clone(&stream), event_sender.clone(), trace.clone())?;
  let request_sender = spawn_server_writer(stream, event_sender.clone(), trace.clone())?;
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
  trace.operation(
    "client",
    &format!(
      "detached client_id={} outcome={}",
      connection.client_id,
      if result.is_ok() { "normal" } else { "error" }
    ),
  );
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
  // Restore the real tty only after the TUI teardown above.
  drop(osc52_splice);
  result
}

fn list_sessions(
  endpoint: &Endpoint,
  config: &lua::AppConfig,
) -> Result<Vec<HeadlessSession>, Box<dyn std::error::Error>> {
  match crate::headless::list_sessions(endpoint) {
    Ok(sessions) => Ok(sessions),
    Err(error) => {
      tracing::error!(
        target: "zmux::operation",
        context = "client.session_picker",
        error = ?error,
        "could not list Sessions"
      );
      config
        .lua
        .notify_error(&format!("Could not list Sessions: {error}"))?;
      Ok(Vec::new())
    }
  }
}

fn run_pre_attach_ui(
  endpoint: &Endpoint,
  terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
  config: &lua::AppConfig,
) -> Result<(lua::LaunchState, Vec<RuntimeCommand>), Box<dyn std::error::Error>> {
  let mut deferred = Vec::new();
  let mut dispatcher =
    KeyDispatcher::new(config.prefix_key, config.sequence_timeout, config.keymap.clone());
  draw_pre_attach_ui(terminal, config)?;

  let handlers = config.lua.event_handlers("PreAttach");
  if !handlers.is_empty() {
    let sessions = list_sessions(endpoint, config)?;
    config.lua.set_session_summaries(&sessions);
  }
  for handler in handlers {
    let commands = config.lua.invoke_event_handler(&handler, &UiEvent {
      name: "PreAttach".to_owned(),
      ..UiEvent::default()
    })?;
    for command in commands {
      match command {
        RuntimeCommand::PreAttachServer { request, callback } => {
          run_pre_attach_server_request(endpoint, config, request, callback, &mut deferred)?;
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
  }

  let mut launch = config.lua.launch_state()?;
  if launch.require_session && launch.session_name.is_none() {
    let picker_query = launch.picker_query.clone();
    pick_session_before_attach(
      endpoint,
      terminal,
      config,
      &mut dispatcher,
      &mut deferred,
      picker_query.as_deref(),
    )?;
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
  query: Option<&str>,
) -> Result<(), Box<dyn std::error::Error>> {
  let sessions = list_sessions(endpoint, config)?;
  if sessions.is_empty() {
    return Ok(());
  }
  config.lua.set_session_summaries(&sessions);
  let (completion, commands) = config.lua.start_session_picker(query)?;
  process_pre_attach_commands(endpoint, config, commands, deferred)?;
  run_pre_attach_input_until(endpoint, terminal, config, dispatcher, deferred, || {
    completion.is_complete()
  })?;
  if let Some(session_id) = completion.selected() {
    let name = sessions
      .iter()
      .find(|session| session.id == session_id)
      .map(|session| session.name.clone());
    config.lua.set_launch_session(name.as_deref())?;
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
    let background = config.lua.style_registry().default_background();
    ui::clear_to_background(frame.buffer_mut(), area, background);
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
      RuntimeCommand::PreAttachServer { request, callback } => {
        run_pre_attach_server_request(endpoint, config, request, callback, deferred)?;
      }
      RuntimeCommand::Redraw => {}
      command => deferred.push(command),
    }
  }
  Ok(())
}

fn resolve_session_id(
  endpoint: &Endpoint,
  name: &str,
) -> Result<String, Box<dyn std::error::Error>> {
  crate::headless::list_sessions(endpoint)?
    .into_iter()
    .find(|session| session.name == name)
    .map(|session| session.id)
    .ok_or_else(|| format!("Session {name} does not exist").into())
}

fn resolve_session_target(
  endpoint: &Endpoint,
  id: &str,
) -> Result<String, Box<dyn std::error::Error>> {
  if id.parse::<u64>().is_ok() {
    Ok(id.to_owned())
  } else {
    resolve_session_id(endpoint, id)
  }
}

fn run_pre_attach_server_request(
  endpoint: &Endpoint,
  config: &lua::AppConfig,
  request: zmux::protocol::HeadlessRequest,
  callback: Option<u64>,
  deferred: &mut Vec<RuntimeCommand>,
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
  // Pre-attach Session targets are names from the launch state, but headless requests
  // address Sessions by stable id.
  let request = match request {
    zmux::protocol::HeadlessRequest::SessionRename {
      id: Some(name),
      name: new_name,
    } => zmux::protocol::HeadlessRequest::SessionRename {
      id: Some(resolve_session_target(endpoint, &name)?),
      name: new_name,
    },
    zmux::protocol::HeadlessRequest::SessionRemove { id: Some(name) } => {
      zmux::protocol::HeadlessRequest::SessionRemove {
        id: Some(resolve_session_target(endpoint, &name)?),
      }
    }
    zmux::protocol::HeadlessRequest::WorkspaceCreate {
      session_id: Some(name),
      name: workspace_name,
      working_directory,
      focus,
    } => zmux::protocol::HeadlessRequest::WorkspaceCreate {
      session_id: Some(resolve_session_target(endpoint, &name)?),
      name: workspace_name,
      working_directory,
      focus,
    },
    other => other,
  };
  let mut stream = transport::connect(endpoint)?;
  write_frame(
    &mut stream,
    &ClientMessage::HeadlessHello(zmux::protocol::HeadlessHello {
      protocol_version: zmux::protocol::PROTOCOL_VERSION,
      working_directory: launch.working_directory,
      shell: current_shell(config.default_shell.as_deref()),
      environment: std::env::vars_os().collect(),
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
      result: Ok(zmux::protocol::HeadlessResult::Created(created)),
    } => {
      if let Some(token) = callback {
        let commands = config.lua.invoke_created_callback(token, &created)?;
        process_pre_attach_commands(endpoint, config, commands, deferred)?;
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
      EnableMouseCapture,
      cursor_shape.terminal_style(),
    ) {
      let _ = disable_raw_mode();
      return Err(error);
    }
    // Best-effort only: this enhancement is optional progressive
    // improvement, so a terminal that cannot provide it must not make
    // the client fail to start.
    #[cfg(not(windows))]
    let _ = execute!(
      stdout,
      PushKeyboardEnhancementFlags(
        KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
          | KeyboardEnhancementFlags::REPORT_EVENT_TYPES
          | KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES,
      )
    );
    Ok(Self)
  }
}

impl Drop for TerminalModeGuard {
  fn drop(&mut self) {
    let mut stdout = io::stdout();
    #[cfg(not(windows))]
    let _ = execute!(stdout, PopKeyboardEnhancementFlags);
    let _ = execute!(
      stdout,
      DisableBracketedPaste,
      DisableMouseCapture,
      SetCursorStyle::DefaultUserShape,
      LeaveAlternateScreen,
      Show
    );
    let _ = disable_raw_mode();
  }
}

/// State returned by the server handshake.
struct InitialConnection {
  /// Connected stream shared by the server reader and writer threads.
  stream: interprocess::local_socket::prelude::LocalSocketStream,
  /// Client identity assigned by the server.
  client_id: u64,
  /// Initial session snapshot.
  session: SessionSnapshot,
  /// Initial terminal snapshots for the session's tabs.
  terminals: Vec<TerminalSnapshot>,
}

/// Builds the environment supplied to newly created PTY shells.
///
/// When OSC 52 forwarding is offered, PTY applications are told so through
/// the environment: `ZMUX_OSC52=1` lets the Server advertise `Ms` via
/// XTGETTCAP, and `TERM_PROGRAM=zmux` identifies the terminal. `$TERM` is
/// left inherited so applications keep the terminfo behavior of the outer
/// terminal; runtime capability queries (XTGETTCAP) are the authoritative
/// signal.
fn pty_environment(osc52_forwarding: bool) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
  let mut environment: Vec<(std::ffi::OsString, std::ffi::OsString)> =
    std::env::vars_os().collect();
  // Never inherit the marker from a parent zmux (or other) session: it must
  // reflect only this Client's own `opt.set_clipboard`.
  environment.retain(|(key, _)| key != zmux::protocol::OSC52_FORWARDING_ENV);
  if osc52_forwarding {
    environment.retain(|(key, _)| key != "TERM_PROGRAM");
    environment.push((
      std::ffi::OsString::from(zmux::protocol::OSC52_FORWARDING_ENV),
      std::ffi::OsString::from("1"),
    ));
    environment.push((std::ffi::OsString::from("TERM_PROGRAM"), std::ffi::OsString::from("zmux")));
  }
  environment
}

fn current_shell(configured_shell: Option<&Path>) -> PathBuf {
  configured_shell.map_or_else(crate::shell::fallback_shell, Path::to_path_buf)
}

/// Connects to the server and completes the client handshake.
///
/// The client sends its protocol version, optional session target, working
/// directory, and PTY viewport. It then waits for both acceptance and the
/// initial session state before returning.
#[allow(clippy::too_many_arguments)] // Handshake fields mirror ClientHello.
fn connect(
  endpoint: &Endpoint,
  session_name: Option<String>,
  create_if_missing: bool,
  fail_if_exists: bool,
  working_directory: PathBuf,
  viewport: Viewport,
  configured_shell: Option<&Path>,
  osc52_forwarding: bool,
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
      environment: pty_environment(osc52_forwarding),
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
/// The emulator owns the current terminal grid used by [`ui::draw`].
struct TerminalView {
  /// Alacritty terminal emulator and screen buffer.
  emulator: TerminalEmulator,
  /// Process exit status, if the process has exited.
  exit_code: Option<u32>,
}

impl TerminalView {
  /// Builds a parser and replays the server's terminal snapshot into it.
  fn from_snapshot(snapshot: TerminalSnapshot) -> Self {
    let mut emulator = TerminalEmulator::new(snapshot.rows, snapshot.columns);
    let _ = emulator.process(&snapshot.bytes, &mut io::sink());
    Self {
      emulator,
      exit_code: snapshot.exit_code,
    }
  }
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
  which_key_scroll: usize,
  which_key_options: crate::lua::WhichKeyOptions,
  /// Client-side text selection in the active tab's pane, if one exists.
  selection: Option<TerminalSelection>,
  /// Pane-local cell where the current button press started.
  pointer_anchor: Option<(u16, u16)>,
  pending_shutdown: Option<(KeyCode, Vec<RuntimeCommand>)>,
  /// Session focused before the current one, by stable identifier; may be stale.
  previous_session_id: Option<u64>,
  /// Lua callback tokens keyed by the request whose created-item id they await.
  created_callbacks: HashMap<u64, u64>,
  /// Where clipboard writes are delivered (`opt.set_clipboard`).
  set_clipboard: ClipboardMode,
  /// How application clipboard-read requests are answered
  /// (`opt.get_clipboard`).
  get_clipboard: GetClipboardMode,
  /// Last text written to the clipboard; answers `buffer` reads without
  /// querying the outer terminal.
  clipboard_cache: Option<String>,
  /// Outstanding OSC 52 read query sent to the outer terminal, if any.
  pending_osc52: Option<PendingOsc52Request>,
}

/// An OSC 52 read query awaiting the outer terminal's reply.
struct PendingOsc52Request {
  tab_id: u64,
  formatter: std::sync::Arc<dyn Fn(&str) -> String + Sync + Send>,
  deadline: Instant,
}

/// Outcome of checking an outstanding OSC 52 read query against its deadline.
enum Osc52Expiry {
  /// No request, or not yet expired.
  None,
  /// Expired and answered from the cache; PTY input for the tab.
  Answered(u64, Vec<u8>),
  /// Expired with no cache fallback.
  Unanswered,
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
      which_key_scroll: 0,
      selection: None,
      pointer_anchor: None,
      which_key_options: crate::lua::WhichKeyOptions::default(),
      pending_shutdown: None,
      previous_session_id: None,
      created_callbacks: HashMap::new(),
      set_clipboard: ClipboardMode::default(),
      get_clipboard: GetClipboardMode::default(),
      clipboard_cache: None,
      pending_osc52: None,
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
    let next_active_tab = snapshot
      .workspaces
      .iter()
      .find(|workspace| workspace.id == snapshot.active_workspace_id)
      .map(|workspace| workspace.active_tab_id);
    if next_active_tab != self.active_tab().map(|tab| tab.id) {
      self.selection = None;
      self.pointer_anchor = None;
    }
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
    let mut inputs = Vec::new();
    for (request, format) in events.clipboard_loads {
      match self.get_clipboard {
        GetClipboardMode::Off => {}
        GetClipboardMode::Buffer => {
          if let Some(text) = &self.clipboard_cache {
            inputs.push(format(text).into_bytes());
          }
        }
        GetClipboardMode::Request | GetClipboardMode::Both => {
          let _ = Osc52Clipboard::write_query(request.selection);
          self.pending_osc52 = Some(PendingOsc52Request {
            tab_id,
            formatter: format,
            deadline: Instant::now() + Duration::from_secs(10),
          });
        }
      }
    }
    inputs
  }

  /// Answers the outstanding OSC 52 read query, if any, with the outer
  /// terminal's reply, returning PTY input for the requesting tab.
  fn fulfill_osc52(&mut self, _selection: char, text: String) -> Option<(u64, Vec<u8>)> {
    let pending = self.pending_osc52.take()?;
    Some((pending.tab_id, (pending.formatter)(&text).into_bytes()))
  }

  /// Expires an outstanding OSC 52 read query past its deadline. Falls back
  /// to the cache when allowed; otherwise reports whether a request expired
  /// unanswered.
  fn expire_osc52(&mut self) -> Osc52Expiry {
    let expired = self
      .pending_osc52
      .as_ref()
      .is_some_and(|pending| Instant::now() >= pending.deadline);
    if !expired {
      return Osc52Expiry::None;
    }
    let pending = self.pending_osc52.take().expect("checked pending");
    if self.get_clipboard.allows_buffer()
      && let Some(text) = &self.clipboard_cache
    {
      return Osc52Expiry::Answered(pending.tab_id, (pending.formatter)(text).into_bytes());
    }
    Osc52Expiry::Unanswered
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
      .flat_map(|workspace| workspace.tabs.iter())
      .map(|tab| {
        let exit_code = self.terminals.get(&tab.id).and_then(|view| view.exit_code);
        TabSnapshot {
          id: tab.id,
          name: tab.name.clone(),
          index: tab.index,
          process: tab.process.clone(),
          directory: tab.directory.clone(),
          selected: self.active_tab().is_some_and(|active| active.id == tab.id),
          previous: self
            .active_workspace()
            .is_some_and(|workspace| workspace.previous_tab_id == Some(tab.id)),
          exit_code,
          program_status: tab.program_status.clone(),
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
  /// Recoverable errors that must be shown to the Client user.
  recoverable_errors: Vec<String>,
  /// Non-error outcomes that must be shown to the Client user as warnings.
  warnings: Vec<String>,
  /// Created-item ids awaiting their Lua callback tokens.
  created: Vec<(u64, String)>,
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
    self
      .recoverable_errors
      .append(&mut other.recoverable_errors);
    self.warnings.append(&mut other.warnings);
    self.created.append(&mut other.created);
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
  /// A recoverable terminal input reader failure.
  InputError(String),
  /// OSC 52 clipboard-read reply from the outer terminal, picked up by the
  /// input splice (`selection`, decoded text).
  Osc52Response(Osc52Reply),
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
      session_id: Some(session.id),
      ..UiEvent::default()
    });
  }
  events.push(UiEvent {
    name: "SessionChanged".to_owned(),
    session_number: Some(session.number.clone()),
    session_id: Some(session.id),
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
      session_id: Some(session.id),
      workspace_id: Some(active_workspace.id),
      workspace_index,
      ..UiEvent::default()
    });
    for tab in active_workspace.tabs.iter() {
      events.push(UiEvent {
        name: "TabCreated".to_owned(),
        session_number: Some(session.number.clone()),
        session_id: Some(session.id),
        workspace_id: Some(active_workspace.id),
        workspace_index,
        tab_id: Some(tab.id),
        index: Some(tab.index),
        ..UiEvent::default()
      });
    }
  }
  events.push(UiEvent {
    name: "WorkspaceChanged".to_owned(),
    session_number: Some(session.number.clone()),
    session_id: Some(session.id),
    workspace_id: Some(active_workspace.id),
    workspace_index,
    ..UiEvent::default()
  });
  if let Some(tab) = active_workspace
    .tabs
    .iter()
    .find(|tab| tab.id == active_workspace.active_tab_id)
  {
    events.push(UiEvent {
      name: "TabSelected".to_owned(),
      session_number: Some(session.number.clone()),
      session_id: Some(session.id),
      workspace_id: Some(active_workspace.id),
      workspace_index,
      tab_id: Some(tab.id),
      index: Some(tab.index),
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
  session.set_clipboard = config.set_clipboard;
  session.get_clipboard = config.get_clipboard;
  let osc52_advertised = config.set_clipboard.forwards_osc52() || config.get_clipboard.enabled();
  for terminal in session.terminals.values_mut() {
    terminal.emulator.set_osc52_advertised(osc52_advertised);
  }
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
      warnings: config.lua.take_warnings(),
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
              trace.operation("config.reload", "succeeded");
              reload_warning = None;
              needs_draw |= effects.redraw;
              if effects.quit {
                break 'event_loop;
              }
            }
            Err(error) => {
              let error_effects = report_recoverable_error(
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
                "Config reload callback",
                error.as_ref(),
              );
              reload_warning =
                Some((format!("Config reload failed: {error}"), now + Duration::from_secs(4)));
              needs_draw |= error_effects.redraw;
            }
          }
        }
        Err(error) => {
          let error_effects = report_recoverable_error(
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
            "Config reload",
            &error,
          );
          reload_warning =
            Some((format!("Config reload failed: {error}"), now + Duration::from_secs(4)));
          needs_draw |= error_effects.redraw;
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
        selection: session.selection,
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
        for (tab_id, input) in &effects.inputs {
          let _ = tab_id;
          send_request(&sender, &mut next_request_id, ClientRequest::Input(input.clone()))?;
        }
        if !effects.events.is_empty()
          || !effects.commands.is_empty()
          || !effects.recoverable_errors.is_empty()
          || !effects.warnings.is_empty()
        {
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
      Ok(ClientEvent::Osc52Response((selection, text))) => {
        trace.mark(&format!(
          "client-osc52-response-received pending={} selection={selection}",
          session.pending_osc52.is_some()
        ));
        if let Some((tab_id, input)) = session.fulfill_osc52(selection, text) {
          let _ = tab_id;
          send_request(&sender, &mut next_request_id, ClientRequest::Input(input))?;
        }
      }
      Ok(ClientEvent::InputError(message)) => {
        let effects = report_recoverable_message(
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
          &message,
        );
        if effects.quit {
          break 'event_loop;
        }
        needs_draw |= effects.redraw;
      }
      Err(RecvTimeoutError::Timeout) => {
        let now = Instant::now();
        match session.expire_osc52() {
          Osc52Expiry::Answered(tab_id, input) => {
            let _ = tab_id;
            send_request(&sender, &mut next_request_id, ClientRequest::Input(input))?;
          }
          Osc52Expiry::Unanswered => {
            let message = "OSC 52 clipboard request timed out".to_owned();
            if session.set_last_error(Some(message.clone())) {
              needs_draw = true;
            }
          }
          Osc52Expiry::None => {}
        }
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
                Err(error) => report_recoverable_error(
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
                  "Key callback",
                  &error,
                ),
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
  stream: Arc<LocalSocketStream>,
  sender: Sender<ClientEvent>,
  trace: Trace,
) -> io::Result<()> {
  thread::Builder::new()
    .name("zmux-server-reader".to_owned())
    .spawn(move || {
      let mut reader = &*stream;
      loop {
        match read_frame::<_, ServerMessage>(&mut reader) {
          Ok(message) => {
            if sender.send(ClientEvent::Server(message)).is_err() {
              break;
            }
          }
          Err(error) => {
            trace.operation("client.server_reader", &format!("connection closed: {error}"));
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
  stream: Arc<LocalSocketStream>,
  sender: Sender<ClientEvent>,
  trace: Trace,
) -> io::Result<Sender<ClientMessage>> {
  let (outgoing, receiver) = mpsc::channel::<ClientMessage>();
  thread::Builder::new()
    .name("zmux-server-writer".to_owned())
    .spawn(move || {
      let mut writer = &*stream;
      while let Ok(message) = receiver.recv() {
        if let Err(error) = write_frame(&mut writer, &message) {
          trace.error("client.server_writer", &error);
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

/// Forwards OSC 52 clipboard-read replies from the input splice into the
/// main client event channel.
fn spawn_osc52_forwarder(
  receiver: mpsc::Receiver<Osc52Reply>,
  sender: Sender<ClientEvent>,
  trace: Trace,
) -> io::Result<thread::JoinHandle<()>> {
  thread::Builder::new()
    .name("zmux-osc52-forwarder".to_owned())
    .spawn(move || {
      while let Ok(reply) = receiver.recv() {
        trace.mark("osc52-forwarder-reply");
        if sender.send(ClientEvent::Osc52Response(reply)).is_err() {
          break;
        }
      }
    })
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
              let _ = sender
                .send(ClientEvent::InputError(format!("Terminal input read failed: {error}")));
              break;
            }
          },
          Ok(false) => {}
          Err(error) => {
            if !stop.load(Ordering::Relaxed) {
              let _ = sender
                .send(ClientEvent::InputError(format!("Terminal input polling failed: {error}")));
            }
            break;
          }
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
      if snapshot.id != session.snapshot.id {
        session.previous_session_id = Some(session.snapshot.id);
      }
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
      if let Err(error) = write_clipboard(session.set_clipboard, &text) {
        let error_message = format!("clipboard: {error}");
        if session.set_last_error(Some(error_message.clone())) {
          effects.events.push(last_error_changed_event());
        }
        effects.recoverable_errors.push(error_message);
      } else {
        session.clipboard_cache = Some(text);
      }
      effects
    }
    ServerMessage::TerminalOutput { tab_id, bytes } => {
      let active = session.active_tab().is_some_and(|tab| tab.id == tab_id);
      if active {
        session.selection = None;
      }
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
    ServerMessage::Created { id, created } => {
      let mut effects = Effects::default();
      if let Some(token) = session.created_callbacks.remove(&id) {
        effects.created.push((token, created));
      }
      effects
    }
    ServerMessage::Reply {
      id,
      result: Err(error),
    } => {
      session.created_callbacks.remove(&id);
      let mut effects = Effects {
        redraw: true,
        ..Effects::default()
      };
      if session.set_last_error(Some(error.clone())) {
        effects.events.push(last_error_changed_event());
      }
      effects
        .recoverable_errors
        .push(format!("Application error: {error}"));
      effects
    }
    ServerMessage::Reply { id, result: Ok(()) } => {
      session.created_callbacks.remove(&id);
      let mut effects = Effects {
        redraw: true,
        ..Effects::default()
      };
      if session.set_last_error(None) {
        effects.events.push(last_error_changed_event());
      }
      effects
    }
    ServerMessage::Warning { message } => Effects {
      redraw: true,
      warnings: vec![message],
      ..Effects::default()
    },
    ServerMessage::SessionList { .. } => Effects::default(),
    ServerMessage::SessionClosed => Effects {
      quit: true,
      events: vec![UiEvent {
        name: "SessionClosed".to_owned(),
        session_number: Some(session.snapshot.number.clone()),
        session_id: Some(session.snapshot.id),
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
/// The diff covers sessions, workspaces, tabs, terminal info, process exits, and
/// active workspace/tab changes. It compares stable IDs rather than positions
/// so reordering does not look like deletion and recreation.
fn diff_session_state(old: &SessionSnapshot, new: &SessionSnapshot) -> Vec<UiEvent> {
  let mut events = Vec::new();
  if old.number != new.number {
    events.push(UiEvent {
      name: "SessionClosed".to_owned(),
      session_number: Some(old.number.clone()),
      session_id: Some(old.id),
      ..UiEvent::default()
    });
    events.push(UiEvent {
      name: "SessionChanged".to_owned(),
      session_number: Some(new.number.clone()),
      session_id: Some(new.id),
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
        session_id: Some(new.id),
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
        session_id: Some(new.id),
        workspace_id: Some(workspace.id),
        workspace_index: Some(index + 1),
        ..UiEvent::default()
      });
    }
  }

  for (workspace_index, workspace) in new.workspaces.iter().enumerate() {
    if let Some(previous) = old
      .workspaces
      .iter()
      .find(|previous| previous.id == workspace.id)
    {
      if previous.name != workspace.name {
        events.push(UiEvent {
          name: "WorkspaceRenamed".to_owned(),
          session_number: Some(new.number.clone()),
          session_id: Some(new.id),
          workspace_id: Some(workspace.id),
          workspace_index: Some(workspace_index + 1),
          workspace_name: Some(workspace.name.clone()),
          ..UiEvent::default()
        });
      }
      if previous.working_directory != workspace.working_directory {
        events.push(UiEvent {
          name: "WorkspaceDirectoryChanged".to_owned(),
          session_number: Some(new.number.clone()),
          session_id: Some(new.id),
          workspace_id: Some(workspace.id),
          workspace_index: Some(workspace_index + 1),
          workspace_directory: Some(workspace.working_directory.clone()),
          ..UiEvent::default()
        });
      }
    }
  }

  for (workspace_index, workspace) in new.workspaces.iter().enumerate() {
    for tab in workspace.tabs.iter() {
      let previous = old
        .workspaces
        .iter()
        .flat_map(|workspace| workspace.tabs.iter())
        .find(|previous| previous.id == tab.id);
      if previous.is_none() {
        events.push(UiEvent {
          name: "TabCreated".to_owned(),
          session_number: Some(new.number.clone()),
          session_id: Some(new.id),
          workspace_id: Some(workspace.id),
          workspace_index: Some(workspace_index + 1),
          tab_id: Some(tab.id),
          index: Some(tab.index),
          ..UiEvent::default()
        });
      }
      if let Some(previous) = previous {
        if previous.process != tab.process || previous.directory != tab.directory {
          events.push(UiEvent {
            name: "TerminalInfoChanged".to_owned(),
            session_number: Some(new.number.clone()),
            session_id: Some(new.id),
            workspace_id: Some(workspace.id),
            tab_id: Some(tab.id),
            process: tab.process.clone(),
            directory: tab.directory.clone(),
            ..UiEvent::default()
          });
        }
        if previous.name != tab.name {
          events.push(UiEvent {
            name: "TabRenamed".to_owned(),
            session_number: Some(new.number.clone()),
            session_id: Some(new.id),
            workspace_id: Some(workspace.id),
            workspace_index: Some(workspace_index + 1),
            tab_id: Some(tab.id),
            index: Some(tab.index),
            tab_name: Some(tab.name.clone()),
            ..UiEvent::default()
          });
        }
        if previous.program_status != tab.program_status {
          events.push(UiEvent {
            name: "TabProgramStatusChanged".to_owned(),
            session_number: Some(new.number.clone()),
            session_id: Some(new.id),
            workspace_id: Some(workspace.id),
            workspace_index: Some(workspace_index + 1),
            tab_id: Some(tab.id),
            index: Some(tab.index),
            program_status: tab.program_status.clone(),
            ..UiEvent::default()
          });
        }
        if previous.exit_code.is_none() && tab.exit_code.is_some() {
          events.push(UiEvent {
            name: "ProcessExited".to_owned(),
            session_number: Some(new.number.clone()),
            session_id: Some(new.id),
            workspace_id: Some(workspace.id),
            workspace_index: Some(workspace_index + 1),
            tab_id: Some(tab.id),
            index: Some(tab.index),
            exit_code: tab.exit_code,
            ..UiEvent::default()
          });
        }
      }
    }
  }
  for (workspace_index, workspace) in old.workspaces.iter().enumerate() {
    for tab in workspace.tabs.iter() {
      if !new
        .workspaces
        .iter()
        .flat_map(|workspace| workspace.tabs.iter())
        .any(|current| current.id == tab.id)
      {
        events.push(UiEvent {
          name: "TabClosed".to_owned(),
          session_number: Some(new.number.clone()),
          session_id: Some(new.id),
          workspace_id: Some(workspace.id),
          workspace_index: Some(workspace_index + 1),
          tab_id: Some(tab.id),
          index: Some(tab.index),
          ..UiEvent::default()
        });
      }
    }
  }

  for (workspace_index, workspace) in new.workspaces.iter().enumerate() {
    for tab in workspace.tabs.iter() {
      let previous_index = old
        .workspaces
        .iter()
        .flat_map(|workspace| workspace.tabs.iter())
        .find(|previous| previous.id == tab.id)
        .map(|previous| previous.index);
      if let Some(previous_index) = previous_index
        && previous_index != tab.index
      {
        events.push(UiEvent {
          name: "TabIndexChanged".to_owned(),
          session_number: Some(new.number.clone()),
          session_id: Some(new.id),
          workspace_id: Some(workspace.id),
          workspace_index: Some(workspace_index + 1),
          tab_id: Some(tab.id),
          index: Some(tab.index),
          previous_index: Some(previous_index),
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
      session_id: Some(new.id),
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
        .find(|tab| Some(tab.id) == current_tab)
        .map(|tab| tab.index)
    });
    let previous_index = old
      .workspaces
      .iter()
      .find(|workspace| workspace.id == old.active_workspace_id)
      .and_then(|workspace| {
        workspace
          .tabs
          .iter()
          .find(|tab| Some(tab.id) == previous_tab)
          .map(|tab| tab.index)
      });
    events.push(UiEvent {
      name: "TabSelected".to_owned(),
      session_number: Some(new.number.clone()),
      session_id: Some(new.id),
      workspace_id: Some(new.active_workspace_id),
      tab_id: current_tab,
      index,
      previous_index,
      ..UiEvent::default()
    });
  }
  events
}

fn report_recoverable_error(
  context: &mut ClientContext<'_>,
  source: &str,
  error: &dyn std::error::Error,
) -> Effects {
  report_recoverable_message(context, &format!("{source}: {error}"))
}

fn report_recoverable_message(context: &mut ClientContext<'_>, message: &str) -> Effects {
  report_notification(context, message, NotificationLevel::Error)
}

fn report_warning_message(context: &mut ClientContext<'_>, message: &str) -> Effects {
  report_notification(context, message, NotificationLevel::Warning)
}

/// Severity passed to the Lua `cmd.ui.notify` callback.
#[derive(Clone, Copy, PartialEq, Eq)]
enum NotificationLevel {
  Error,
  Warning,
}

fn report_notification(
  context: &mut ClientContext<'_>,
  message: &str,
  level: NotificationLevel,
) -> Effects {
  if level == NotificationLevel::Error {
    let error = std::io::Error::other(message.to_owned());
    context.trace.error("client.recoverable_error", &error);
  }
  let notified = match level {
    NotificationLevel::Error => context.lua.notify_error(message),
    NotificationLevel::Warning => context.lua.notify_warning(message),
  };
  let commands = match notified {
    Ok(commands) => commands,
    Err(error) => {
      context.trace.error("lua.error_notification", &error);
      context.session.key_warning = Some((
        format!("{message} (notification failed: {error})"),
        Instant::now() + Duration::from_secs(3),
      ));
      return Effects {
        redraw: true,
        ..Effects::default()
      };
    }
  };
  match execute_runtime_commands(commands, context) {
    Ok(effects) => effects,
    Err(error) => {
      context
        .trace
        .error("lua.error_notification_commands", error.as_ref());
      context.session.key_warning = Some((
        format!("{message} (notification failed: {error})"),
        Instant::now() + Duration::from_secs(3),
      ));
      Effects {
        redraw: true,
        ..Effects::default()
      }
    }
  }
}

fn execute_pending_ui_lifecycle_callbacks(
  context: &mut ClientContext<'_>,
) -> Result<Effects, Box<dyn std::error::Error>> {
  let commands = match context.lua.flush_ui_lifecycle_callbacks() {
    Ok(commands) => commands,
    Err(error) => {
      return Ok(report_recoverable_error(context, "UI lifecycle callback", &error));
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
/// Routes one mouse event: the which-key popup, then the topmost UI element or
/// node under the pointer, then selection or PTY input for the focused tab.
fn handle_mouse_event(
  mouse: MouseEvent,
  context: &mut ClientContext<'_>,
) -> Result<Effects, Box<dyn std::error::Error>> {
  let outer = Rect::new(0, 0, context.outer_size.0, context.outer_size.1);
  let is_press = matches!(mouse.kind, MouseEventKind::Down(_));
  if context.dispatcher.is_leader() {
    let popup = WhichKeyPopup {
      prefix: context.dispatcher.sequence().to_vec(),
      completions: context.dispatcher.completions(),
      scroll_offset: context.session.which_key_scroll,
      options: context.session.which_key_options,
    };
    let inside = popup
      .layout(outer)
      .is_some_and(|layout| rect_contains(layout.outer, mouse.column, mouse.row));
    if is_press && !inside {
      context.dispatcher.cancel_leader();
      return Ok(Effects {
        redraw: true,
        events: vec![UiEvent {
          name: "LeaderModeChanged".to_owned(),
          active: Some(false),
          ..UiEvent::default()
        }],
        ..Effects::default()
      });
    }
    return Ok(Effects::default());
  }

  let mut redraw = false;
  if is_press && context.session.selection.take().is_some() {
    redraw = true;
  }
  if let Some(hit) = context.lua.ui_hit_test(mouse.column, mouse.row) {
    context.session.pointer_anchor = None;
    let event = ui_mouse_event(mouse, hit.area);
    return match context.lua.invoke_ui_mouse_callback(hit.id, event) {
      Ok(commands) => execute_runtime_commands(commands, context),
      Err(error) => Ok(report_recoverable_error(context, "UI mouse callback", &error)),
    };
  }
  if context.lua.focused_ui_captures_input() {
    context.session.pointer_anchor = None;
    return Ok(Effects::default());
  }

  let options = traced_lua(context.trace, "lua.sync_options mouse", context.lua.sync_options())?;
  let pane = ui::layout(outer, &options).pane;
  let report = pty_mouse_report(mouse, pane);
  match mouse.kind {
    MouseEventKind::Down(_) => {
      context.session.pointer_anchor = report.map(|_| clamped_pane_cell(mouse, pane));
      if let Some(report) = report {
        forward_mouse_report(context, report)?;
      }
    }
    MouseEventKind::Drag(_) => {
      let forwarded = match report {
        Some(report) => forward_mouse_report(context, report)?,
        None => false,
      };
      if !forwarded && let Some(anchor) = context.session.pointer_anchor {
        context.session.selection = Some(TerminalSelection {
          anchor,
          focus: clamped_pane_cell(mouse, pane),
        });
        redraw = true;
      }
    }
    MouseEventKind::Up(_) => {
      if let Some(report) = report {
        forward_mouse_report(context, report)?;
      }
      context.session.pointer_anchor = None;
      if let Some(selection) = context.session.selection
        && let Some(terminal) = context.session.active_terminal()
      {
        let text = terminal.emulator.selected_text(selection);
        if !text.is_empty() {
          if let Err(error) = write_clipboard(context.session.set_clipboard, &text) {
            return Ok(report_recoverable_error(context, "selection copy", &error));
          }
          context.session.clipboard_cache = Some(text);
        }
      }
    }
    _ => {
      if let Some(report) = report {
        forward_mouse_report(context, report)?;
      }
    }
  }
  Ok(Effects {
    redraw,
    ..Effects::default()
  })
}

/// Sends a PTY mouse report if the focused tab's application requested it.
///
/// Returns whether the report was sent.
fn forward_mouse_report(
  context: &mut ClientContext<'_>,
  report: MouseReport,
) -> Result<bool, Box<dyn std::error::Error>> {
  let bytes = context
    .session
    .active_terminal()
    .and_then(|terminal| terminal.emulator.encode_mouse(report));
  let Some(bytes) = bytes else {
    return Ok(false);
  };
  send_request(context.sender, context.next_request_id, ClientRequest::Input(bytes))?;
  Ok(true)
}

/// Returns the pane-local `(row, column)` for a pointer position, clamped into the pane.
fn clamped_pane_cell(mouse: MouseEvent, pane: Rect) -> (u16, u16) {
  let row = mouse.row.clamp(
    pane.y,
    pane
      .y
      .saturating_add(pane.height.saturating_sub(1))
      .max(pane.y),
  );
  let column = mouse.column.clamp(
    pane.x,
    pane
      .x
      .saturating_add(pane.width.saturating_sub(1))
      .max(pane.x),
  );
  (row - pane.y, column - pane.x)
}

fn rect_contains(rect: Rect, column: u16, row: u16) -> bool {
  column >= rect.x
    && column < rect.x.saturating_add(rect.width)
    && row >= rect.y
    && row < rect.y.saturating_add(rect.height)
}

/// Builds the Lua payload for an element or node `on_mouse` callback.
fn ui_mouse_event(mouse: MouseEvent, area: Rect) -> lua::UiMouseEvent {
  let (kind, button, direction) = match mouse.kind {
    MouseEventKind::Down(button) => ("press", Some(button_name(button)), None),
    MouseEventKind::Up(button) => ("release", Some(button_name(button)), None),
    MouseEventKind::Drag(button) => ("drag", Some(button_name(button)), None),
    MouseEventKind::Moved => ("move", None, None),
    MouseEventKind::ScrollUp => ("scroll", None, Some("up")),
    MouseEventKind::ScrollDown => ("scroll", None, Some("down")),
    MouseEventKind::ScrollLeft => ("scroll", None, Some("left")),
    MouseEventKind::ScrollRight => ("scroll", None, Some("right")),
  };
  let modifiers = mouse.modifiers;
  lua::UiMouseEvent {
    kind,
    button,
    direction,
    shift: modifiers.contains(crossterm::event::KeyModifiers::SHIFT),
    alt: modifiers.contains(crossterm::event::KeyModifiers::ALT),
    ctrl: modifiers.contains(crossterm::event::KeyModifiers::CONTROL),
    row: mouse.row.saturating_sub(area.y),
    column: mouse.column.saturating_sub(area.x),
  }
}

fn button_name(button: MouseButton) -> &'static str {
  match button {
    MouseButton::Left => "left",
    MouseButton::Middle => "middle",
    MouseButton::Right => "right",
  }
}

/// Converts a crossterm mouse event into a PTY report for the tab content `pane`.
///
/// Returns `None` when the pointer is outside the pane. Coordinates are
/// pane-local and 0-based; the emulator adds the 1-based SGR offset.
fn pty_mouse_report(event: MouseEvent, pane: Rect) -> Option<MouseReport> {
  let inside = event.column >= pane.x
    && event.column < pane.x.saturating_add(pane.width)
    && event.row >= pane.y
    && event.row < pane.y.saturating_add(pane.height);
  if !inside {
    return None;
  }
  let shift = event
    .modifiers
    .contains(crossterm::event::KeyModifiers::SHIFT);
  let alt = event
    .modifiers
    .contains(crossterm::event::KeyModifiers::ALT);
  let ctrl = event
    .modifiers
    .contains(crossterm::event::KeyModifiers::CONTROL);
  let modifier_bits =
    if shift { 4 } else { 0 } | if alt { 8 } else { 0 } | if ctrl { 16 } else { 0 };
  let (activity, base_code, release) = match event.kind {
    MouseEventKind::Down(button) => (MouseActivity::Button, button_code(button), false),
    MouseEventKind::Up(button) => (MouseActivity::Button, button_code(button), true),
    MouseEventKind::Drag(button) => (MouseActivity::Drag, button_code(button) + 32, false),
    MouseEventKind::Moved => (MouseActivity::Motion, 3 + 32, false),
    MouseEventKind::ScrollUp => (MouseActivity::Button, 64, false),
    MouseEventKind::ScrollDown => (MouseActivity::Button, 65, false),
    MouseEventKind::ScrollLeft => (MouseActivity::Button, 66, false),
    MouseEventKind::ScrollRight => (MouseActivity::Button, 67, false),
  };
  Some(MouseReport {
    activity,
    code: base_code | modifier_bits,
    release,
    column: event.column - pane.x,
    row: event.row - pane.y,
  })
}

fn button_code(button: MouseButton) -> u8 {
  match button {
    MouseButton::Left => 0,
    MouseButton::Middle => 1,
    MouseButton::Right => 2,
  }
}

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
        Err(error) => report_recoverable_error(context, "UI key callback", &error),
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
        Err(error) => report_recoverable_error(context, "UI key callback", &error),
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
              effects.merge(report_recoverable_error(context, "Key callback", &error));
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
            return Ok(report_recoverable_error(context, "UI paste callback", &error));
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
    Event::Mouse(mouse) => handle_mouse_event(mouse, context),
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
  send_tracked_request_with_callback(context, effects, request, None)
}

/// Sends a tracked request and, when a callback token is given, remembers it so the
/// created-item id from the Server can be delivered to that callback.
fn send_tracked_request_with_callback(
  context: &mut ClientContext<'_>,
  effects: &mut Effects,
  request: ClientRequest,
  callback: Option<u64>,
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
  if let Some(token) = callback {
    context.session.created_callbacks.insert(id, token);
  }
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
  for (token, created) in std::mem::take(&mut effects.created) {
    match context.lua.invoke_created_callback(token, &created) {
      Ok(commands) => effects.merge(execute_runtime_commands(commands, context)?),
      Err(error) => effects.merge(report_recoverable_message(context, &error.to_string())),
    }
  }
  let errors = std::mem::take(&mut effects.recoverable_errors);
  for error in errors {
    effects.merge(report_recoverable_message(context, &error));
  }
  report_pending_warnings(&mut effects, context);
  let mut pending: VecDeque<_> = effects.events.drain(..).collect();
  let mut dispatched = 0;
  while let Some(event) = pending.pop_front() {
    dispatched += 1;
    if dispatched > MAX_CALLBACK_COMMANDS {
      return Err("Lua callback command/event loop exceeded its safety limit".into());
    }
    let callbacks = context.lua.matching_event_handlers(&event);
    let node_callbacks = context.lua.ui_node_event_handlers(&event);
    if !callbacks.is_empty() || !node_callbacks.is_empty() {
      traced_lua(
        context.trace,
        "lua.sync_state event dispatch",
        context.lua.sync_state(&context.session.snapshot_for_lua(
          context.dispatcher.is_leader(),
          context.outer_size.0,
          context.outer_size.1,
        )),
      )?;
    }
    for (handler_index, callback) in callbacks.into_iter().enumerate() {
      let callback_context =
        format!("lua.event_callback event={} handler={handler_index}", event.name);
      context.trace.mark(&format!("{callback_context} start"));
      let commands = match context.lua.invoke_event_handler(&callback, &event) {
        Ok(commands) => commands,
        Err(error) => {
          effects.merge(report_recoverable_error(context, &callback_context, &error));
          continue;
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
    for (node_id, functions, callback) in node_callbacks {
      // An earlier callback in this dispatch may have destroyed this node.
      if !context.lua.ui_node_exists(node_id) {
        continue;
      }
      let callback_context =
        format!("lua.ui_node_event_callback event={} node={node_id}", event.name);
      context.trace.mark(&format!("{callback_context} start"));
      let commands = match context
        .lua
        .invoke_ui_node_event_handler(&functions, &callback, &event)
      {
        Ok(commands) => commands,
        Err(error) => {
          effects.merge(report_recoverable_error(context, &callback_context, &error));
          continue;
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
    if closes_scope(&event.name) {
      let snapshot = context.session.snapshot_for_lua(
        context.dispatcher.is_leader(),
        context.outer_size.0,
        context.outer_size.1,
      );
      context.lua.prune_closed_scopes(&snapshot);
    }
  }
  report_pending_warnings(&mut effects, context);
  Ok(effects)
}

/// Reports queued UI warnings through the overridable Lua notification callback.
fn report_pending_warnings(effects: &mut Effects, context: &mut ClientContext<'_>) {
  let mut warnings = std::mem::take(&mut effects.warnings);
  warnings.append(&mut context.lua.take_warnings());
  for warning in warnings {
    effects.merge(report_warning_message(context, &warning));
  }
}

/// Returns whether an event reports that a Session, Workspace, or Tab is gone.
///
/// Subscriptions scoped to such an object are removed after the event is
/// dispatched, so the closing event itself still reaches them.
fn closes_scope(name: &str) -> bool {
  matches!(name, "SessionClosed" | "WorkspaceClosed" | "TabClosed")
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
      RuntimeCommand::CreateWorkspace {
        session_id,
        working_directory,
        name,
        focus,
        callback,
      } => send_tracked_request_with_callback(
        context,
        &mut effects,
        ClientRequest::CreateWorkspace {
          session_id,
          working_directory,
          name,
          focus,
        },
        callback,
      )?,
      RuntimeCommand::UpdateWorkspace {
        id,
        working_directory,
        name,
      } => send_tracked_request(context, &mut effects, ClientRequest::EditWorkspace {
        id,
        working_directory,
        name,
      })?,
      RuntimeCommand::SelectWorkspace(id) => {
        send_tracked_request(context, &mut effects, ClientRequest::SelectWorkspace(id))?;
      }
      RuntimeCommand::LastWorkspace => {
        send_tracked_request(context, &mut effects, ClientRequest::LastWorkspace)?;
      }
      RuntimeCommand::LastSession => match context.session.previous_session_id {
        Some(session_id) => {
          send_tracked_request(context, &mut effects, ClientRequest::SwitchLastSession {
            session_id,
          })?
        }
        None => effects.warnings.push("No previous Session".to_owned()),
      },
      RuntimeCommand::CloseWorkspace { id } => {
        send_tracked_request(context, &mut effects, ClientRequest::CloseWorkspace { id })?;
      }
      RuntimeCommand::Detach => {
        send_tracked_request(context, &mut effects, ClientRequest::Detach)?;
        effects.quit = true;
      }
      RuntimeCommand::KillSession { id } => {
        send_tracked_request(context, &mut effects, ClientRequest::KillSession { id })?
      }
      RuntimeCommand::SwitchSession(name) => {
        send_tracked_request(context, &mut effects, ClientRequest::SwitchSession(name))?
      }
      RuntimeCommand::CreateSession {
        name,
        working_directory,
        workspace_name,
        callback,
      } => send_tracked_request_with_callback(
        context,
        &mut effects,
        ClientRequest::CreateSession {
          name,
          working_directory,
          workspace_name,
        },
        callback,
      )?,
      RuntimeCommand::SwitchSessionById(id) => {
        send_tracked_request(context, &mut effects, ClientRequest::SwitchSessionById(id))?
      }
      RuntimeCommand::StopServer => {
        send_tracked_request(context, &mut effects, ClientRequest::StopServer)?;
        effects.quit = true;
      }
      RuntimeCommand::NewTab {
        workspace_id,
        name,
        command,
        focus,
        callback,
      } => send_tracked_request_with_callback(
        context,
        &mut effects,
        ClientRequest::NewTab {
          workspace_id,
          name,
          command,
          focus,
        },
        callback,
      )?,
      RuntimeCommand::LastTab => {
        send_tracked_request(context, &mut effects, ClientRequest::LastTab)?
      }
      RuntimeCommand::CloseTab { id } => {
        send_tracked_request(context, &mut effects, ClientRequest::CloseTab { id })?
      }
      RuntimeCommand::SelectTab(index) => {
        send_tracked_request(context, &mut effects, ClientRequest::SelectTab(index))?
      }
      RuntimeCommand::SelectTabById(id) => {
        send_tracked_request(context, &mut effects, ClientRequest::SelectTabById(id))?
      }
      RuntimeCommand::RenameTab { id, name } => {
        send_tracked_request(context, &mut effects, ClientRequest::RenameTab { id, name })?
      }
      RuntimeCommand::MoveTab { id, index } => {
        send_tracked_request(context, &mut effects, ClientRequest::MoveTab { id, index })?
      }
      RuntimeCommand::SendTab { id, text } => {
        send_tracked_request(context, &mut effects, ClientRequest::SendTab { id, text })?
      }
      RuntimeCommand::SendTabKey { id, keys } => {
        send_tracked_request(context, &mut effects, ClientRequest::SendTabKey { id, keys })?
      }
      RuntimeCommand::RenameSession { id, name } => {
        send_tracked_request(context, &mut effects, ClientRequest::RenameSession { id, name })?
      }
      RuntimeCommand::ReloadConfig => context.lua.request_config_reload(),
      RuntimeCommand::PreAttachServer { .. } => {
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
  session.set_clipboard = candidate.set_clipboard;
  session.get_clipboard = candidate.get_clipboard;
  let osc52_advertised =
    candidate.set_clipboard.forwards_osc52() || candidate.get_clipboard.enabled();
  for terminal in session.terminals.values_mut() {
    terminal.emulator.set_osc52_advertised(osc52_advertised);
  }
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
      warnings: config.lua.take_warnings(),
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
    Effects,
    TerminalView,
    client_ready_events,
    diff_session_state,
    dispatch_ui_events,
    execute_runtime_commands,
    handle_input,
    handle_server_message,
    initial_session_events,
    process_pre_attach_commands,
    pty_environment,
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
  fn pty_environment_advertises_osc52_only_when_forwarding() {
    let plain = pty_environment(false);
    assert!(
      plain
        .iter()
        .all(|(key, _)| key != zmux::protocol::OSC52_FORWARDING_ENV)
    );

    let forwarding = pty_environment(true);
    assert!(
      forwarding
        .iter()
        .any(|(key, value)| key == zmux::protocol::OSC52_FORWARDING_ENV && value == "1")
    );
    assert!(
      forwarding
        .iter()
        .any(|(key, value)| key == "TERM_PROGRAM" && value == "zmux")
    );
  }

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
      id: 1,
      number: "1".to_owned(),
      workspaces: vec![WorkspaceSnapshot {
        id: 7,
        name: "work".to_owned(),
        explicit_name: None,
        working_directory: std::path::PathBuf::from("/work"),
        tabs: Vec::new(),
        active_tab_id: 0,
        previous_tab_id: None,
      }],
      active_workspace_id: 7,
      previous_workspace_id: None,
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
      id: 1,
      number: number.to_owned(),
      workspaces: vec![WorkspaceSnapshot {
        id: workspace_id,
        name: "work".to_owned(),
        explicit_name: None,
        working_directory: std::path::PathBuf::from("/work"),
        tabs: Vec::new(),
        active_tab_id: 0,
        previous_tab_id: None,
      }],
      active_workspace_id: workspace_id,
      previous_workspace_id: None,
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
  fn tab_name_changes_emit_tab_renamed_with_the_new_name() {
    let snapshot = |name: &str| SessionSnapshot {
      id: 1,
      number: "1".to_owned(),
      workspaces: vec![zmux::protocol::WorkspaceSnapshot {
        id: 1,
        name: "project".to_owned(),
        explicit_name: None,
        working_directory: std::path::PathBuf::from("/work"),
        tabs: vec![zmux::protocol::TabSnapshot {
          id: 3,
          name: name.to_owned(),
          index: 1,
          process: None,
          directory: None,
          exit_code: None,
          program_status: None,
        }],
        active_tab_id: 3,
        previous_tab_id: None,
      }],
      active_workspace_id: 1,
      previous_workspace_id: None,
    };

    let events = diff_session_state(&snapshot("1"), &snapshot("build"));
    let renamed = events
      .iter()
      .find(|event| event.name == "TabRenamed")
      .expect("TabRenamed event");
    assert_eq!(renamed.tab_name.as_deref(), Some("build"));
    assert_eq!(renamed.tab_id, Some(3));
    assert_eq!(renamed.session_id, Some(1));

    let unchanged = diff_session_state(&snapshot("build"), &snapshot("build"));
    assert!(unchanged.iter().all(|event| event.name != "TabRenamed"));
  }

  #[test]
  fn workspace_field_changes_emit_granular_events() {
    let snapshot = |name: &str, directory: &str| SessionSnapshot {
      id: 1,
      number: "1".to_owned(),
      workspaces: vec![zmux::protocol::WorkspaceSnapshot {
        id: 1,
        name: name.to_owned(),
        explicit_name: None,
        working_directory: std::path::PathBuf::from(directory),
        tabs: Vec::new(),
        active_tab_id: 0,
        previous_tab_id: None,
      }],
      active_workspace_id: 1,
      previous_workspace_id: None,
    };

    let events = diff_session_state(&snapshot("project", "/work"), &snapshot("docs", "/docs"));
    let renamed = events
      .iter()
      .find(|event| event.name == "WorkspaceRenamed")
      .expect("WorkspaceRenamed event");
    assert_eq!(renamed.workspace_name.as_deref(), Some("docs"));
    assert_eq!(renamed.workspace_id, Some(1));
    let changed = events
      .iter()
      .find(|event| event.name == "WorkspaceDirectoryChanged")
      .expect("WorkspaceDirectoryChanged event");
    assert_eq!(changed.workspace_directory.as_deref(), Some(std::path::Path::new("/docs")));

    let unchanged = diff_session_state(&snapshot("docs", "/docs"), &snapshot("docs", "/docs"));
    assert!(
      unchanged
        .iter()
        .all(|event| event.name != "WorkspaceRenamed" && event.name != "WorkspaceDirectoryChanged")
    );
  }

  #[test]
  fn terminal_info_changes_emit_process_and_directory() {
    let snapshot = |process: Option<&str>, directory: Option<&str>| SessionSnapshot {
      id: 1,
      number: "1".to_owned(),
      workspaces: vec![zmux::protocol::WorkspaceSnapshot {
        id: 1,
        name: "project".to_owned(),
        explicit_name: None,
        working_directory: std::path::PathBuf::from("/work"),
        tabs: vec![zmux::protocol::TabSnapshot {
          id: 3,
          name: "1".to_owned(),
          index: 1,
          process: process.map(str::to_owned),
          directory: directory.map(std::path::PathBuf::from),
          exit_code: None,
          program_status: None,
        }],
        active_tab_id: 3,
        previous_tab_id: None,
      }],
      active_workspace_id: 1,
      previous_workspace_id: None,
    };

    let events = diff_session_state(
      &snapshot(Some("shell"), Some("/work")),
      &snapshot(Some("nvim"), Some("/work/src")),
    );
    let info = events
      .iter()
      .find(|event| event.name == "TerminalInfoChanged")
      .expect("TerminalInfoChanged event");
    assert_eq!(info.process.as_deref(), Some("nvim"));
    assert_eq!(info.directory.as_deref(), Some(std::path::Path::new("/work/src")));
    assert_eq!(info.tab_id, Some(3));

    let unchanged =
      diff_session_state(&snapshot(Some("nvim"), None), &snapshot(Some("nvim"), None));
    assert!(
      unchanged
        .iter()
        .all(|event| event.name != "TerminalInfoChanged")
    );
  }

  #[test]
  fn manual_reload_commands_set_a_client_reload_request() {
    let config = lua::load_config("").expect("default config");
    let snapshot = SessionSnapshot {
      id: 1,
      number: "1".to_owned(),
      workspaces: Vec::new(),
      active_workspace_id: 0,
      previous_workspace_id: None,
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
  fn workspace_mutation_commands_send_server_requests() {
    let config = lua::load_config("").expect("default configuration");
    let mut session = ClientSession::new(
      SessionSnapshot {
        id: 1,
        number: "1".to_owned(),
        workspaces: Vec::new(),
        active_workspace_id: 0,
        previous_workspace_id: None,
      },
      Vec::new(),
      Viewport {
        rows: 24,
        columns: 80,
      },
    );
    let mut outer_size = (80, 24);
    let mut viewport = Viewport {
      rows: 24,
      columns: 80,
    };
    let mut dispatcher = KeyDispatcher::new(
      normalize_prefix_key("<C-Space>").expect("prefix"),
      Duration::from_millis(700),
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

    let effects = execute_runtime_commands(
      vec![
        RuntimeCommand::CreateWorkspace {
          session_id: None,
          working_directory: "/work/new".into(),
          name: None,
          focus: true,
          callback: None,
        },
        RuntimeCommand::UpdateWorkspace {
          id: Some(7),
          working_directory: "/work/updated".into(),
          name: Some("renamed".to_owned()),
        },
      ],
      &mut context,
    )
    .expect("send Workspace mutations");

    assert_eq!(effects.awaited_requests, vec![1, 2]);
    assert_eq!(receiver.try_iter().collect::<Vec<_>>(), vec![
      ClientMessage::Request {
        id: 1,
        request: ClientRequest::CreateWorkspace {
          session_id: None,
          working_directory: "/work/new".into(),
          name: None,
          focus: true,
        },
      },
      ClientMessage::Request {
        id: 2,
        request: ClientRequest::EditWorkspace {
          id: Some(7),
          working_directory: "/work/updated".into(),
          name: Some("renamed".to_owned()),
        },
      },
    ]);
  }

  #[test]
  fn last_error_changes_emit_targeted_ui_events_and_notifications() {
    use ratatui::{
      buffer::Buffer,
      layout::Rect,
    };

    let config =
      lua::load_config(r#"cmd.key.bind("nh", function() cmd.ui.show_notifications() end)"#)
        .expect("notification history keybinding");
    let snapshot = SessionSnapshot {
      id: 1,
      number: "1".to_owned(),
      workspaces: Vec::new(),
      active_workspace_id: 0,
      previous_workspace_id: None,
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
    assert_eq!(repeated.recoverable_errors, ["Application error: command failed"]);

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
    let mut outer_size = (80, 24);
    let mut viewport = Viewport {
      rows: 24,
      columns: 80,
    };
    let mut dispatcher = KeyDispatcher::new(
      normalize_prefix_key("<C-Space>").expect("prefix"),
      Duration::from_millis(700),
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
    dispatch_ui_events(failed, &mut context).expect("notify handled Server error");
    dispatch_ui_events(repeated, &mut context).expect("notify repeated Server error");
    let binding = config
      .keymap
      .binding_for(&crate::input::key_notation::parse_key_notation("nh").expect("history key"))
      .expect("notification history binding");
    config
      .lua
      .invoke_key_callback(&binding)
      .expect("open notification history");
    let area = Rect::new(0, 0, 80, 24);
    let mut buffer = Buffer::empty(area);
    config.lua.render_ui_elements(area, &mut buffer);
    let rendered = buffer
      .content
      .iter()
      .map(|cell| cell.symbol())
      .collect::<String>();
    assert!(rendered.contains("Application error: command failed"));
    assert!(rendered.contains("1/2"), "repeated errors should each be retained");
  }

  #[test]
  fn queued_ui_key_warnings_are_reported_as_notifications() {
    use ratatui::layout::Rect;

    let config = lua::load_config(
      r#"
        cmd.key.bind("nh", function() cmd.ui.show_notifications() end)
        local content = cmd.ui.text({ text = "Body" })
        cmd.ui.create({
          type = "modal",
          content = content,
          keys = {
            { key = "<CR>", action = function() end },
            { key = "<return>", action = function() end },
          },
        })
      "#,
    )
    .expect("duplicate key config");
    let snapshot = SessionSnapshot {
      id: 1,
      number: "1".to_owned(),
      workspaces: Vec::new(),
      active_workspace_id: 0,
      previous_workspace_id: None,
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
      Duration::from_millis(700),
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

    dispatch_ui_events(Effects::default(), &mut context).expect("report queued warning");

    let binding = config
      .keymap
      .binding_for(&crate::input::key_notation::parse_key_notation("nh").expect("history key"))
      .expect("notification history binding");
    config
      .lua
      .invoke_key_callback(&binding)
      .expect("open notification history");
    let area = Rect::new(0, 0, 80, 24);
    let mut buffer = ratatui::buffer::Buffer::empty(area);
    config.lua.render_ui_elements(area, &mut buffer);
    let rendered = buffer
      .content
      .iter()
      .map(|cell| cell.symbol())
      .collect::<String>();
    assert!(
      rendered.contains("Duplicate UI key binding '<CR>'; later binding wins"),
      "warning should be shown in notification history"
    );
    assert!(config.lua.take_warnings().is_empty(), "warnings are drained once");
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
        picker_query: None,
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
    assert_eq!(commands, vec![RuntimeCommand::NewTab {
      workspace_id: None,
      name: None,
      command: None,
      focus: true,
      callback: None,
    }]);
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
        picker_query: None,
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
    assert_eq!(second, vec![RuntimeCommand::NewTab {
      workspace_id: None,
      name: None,
      callback: None,
      command: None,
      focus: true,
    }]);
  }

  // Developer approved: do not remove.
  #[test]
  fn lua_event_callback_errors_are_notified_without_running_queued_commands() {
    use ratatui::{
      buffer::Buffer,
      layout::Rect,
    };

    let config = lua::load_config(
      r#"
            cmd.event.on("TabSelected", function(event)
                cmd.tab.next()
                if event.index == 1 then
                    error("expected callback failure")
                end
            end)
            cmd.key.bind("nh", function() cmd.ui.show_notifications() end)
            "#,
    )
    .expect("event callback config");
    let snapshot = SessionSnapshot {
      id: 1,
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
            index: 1,
            process: Some("shell-one".to_owned()),
            directory: None,
            exit_code: None,
            program_status: None,
          },
          TabSnapshot {
            id: 21,
            name: "2".to_owned(),
            index: 2,
            process: Some("shell-two".to_owned()),
            directory: None,
            exit_code: None,
            program_status: None,
          },
        ],
        active_tab_id: 20,
        previous_tab_id: None,
      }],
      active_workspace_id: 4,
      previous_workspace_id: None,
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

    let effects = dispatch_ui_events(
      Effects {
        events: vec![lua::AppEvent {
          name: "TabSelected".to_owned(),
          index: Some(1),
          ..lua::AppEvent::default()
        }],
        ..Effects::default()
      },
      &mut context,
    )
    .expect("recover from a failed Lua callback");
    assert!(effects.redraw);
    assert!(matches!(receiver.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)));

    let binding = config
      .keymap
      .binding_for(
        &crate::input::key_notation::parse_key_notation("nh").expect("notification history key"),
      )
      .expect("notification history binding");
    config
      .lua
      .invoke_key_callback(&binding)
      .expect("open notification history");

    let area = Rect::new(0, 0, 80, 24);
    let mut buffer = Buffer::empty(area);
    config.lua.render_ui_elements(area, &mut buffer);
    let rendered = buffer
      .content
      .iter()
      .map(|cell| cell.symbol())
      .collect::<String>();
    assert!(
      rendered.contains("expected callback failure"),
      "callback errors should be retained in notification history: {rendered:?}"
    );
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
      id: 1,
      number: "1".to_owned(),
      workspaces: Vec::new(),
      active_workspace_id: 0,
      previous_workspace_id: None,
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
      id: 1,
      number: "1".to_owned(),
      workspaces: Vec::new(),
      active_workspace_id: 0,
      previous_workspace_id: None,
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
          on_blur = function() cmd.tab.remove() end,
          keys = {
            { key = "x", action = function(_, key)
              assert(key.key == "x")
              label.set("text", "Changed")
            end },
            { key = "a", action = function() cmd.tab.remove() end },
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
      id: 1,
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
            index: 1,
            process: Some("first".to_owned()),
            directory: None,
            exit_code: None,
            program_status: None,
          },
          TabSnapshot {
            id: 2,
            name: "2".to_owned(),
            index: 2,
            process: Some("second".to_owned()),
            directory: None,
            exit_code: None,
            program_status: None,
          },
        ],
        active_tab_id: 1,
        previous_tab_id: None,
      }],
      active_workspace_id: 1,
      previous_workspace_id: None,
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
        request: ClientRequest::CloseTab { id: Some(1) },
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
      id: 1,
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
            index: 1,
            process: Some("first".to_owned()),
            directory: None,
            exit_code: None,
            program_status: None,
          },
          TabSnapshot {
            id: 2,
            name: "2".to_owned(),
            index: 2,
            process: Some("second".to_owned()),
            directory: None,
            exit_code: None,
            program_status: None,
          },
        ],
        active_tab_id: 1,
        previous_tab_id: None,
      }],
      active_workspace_id: 1,
      previous_workspace_id: None,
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
    let _spawn_guard = crate::shell::test_spawn_lock();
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
      crate::headless::ScriptInput::Source("cmd.session.create({ name = 'project' })".to_owned()),
      &[],
      std::env::current_dir().expect("current directory"),
    )
    .expect("create server Session before Client attachment");

    // Any existing directory works; use the current one rather than the
    // Unix-only "/tmp", which does not exist on Windows.
    let working_directory = std::env::current_dir().expect("current directory");
    let config = lua::load_config_with_context(
      &r#"
        cmd.event.on("PreAttach", function()
          cmd.pre_attach.workspace.create({
            working_directory = __WORKING_DIRECTORY__,
            name = "review",
            callback = function(id)
              cmd.pre_attach.tab.create({ workspace = id, name = "shell" })
            end,
          })
        end)
      "#
      .replace("__WORKING_DIRECTORY__", &format!("{working_directory:?}")),
      &[],
      LaunchState {
        command: "attach".to_owned(),
        session_name: Some("project".to_owned()),
        create_if_missing: false,
        fail_if_exists: false,
        require_session: true,
        picker_query: None,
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

    let session_id = super::resolve_session_id(&endpoint, "project").expect("resolve Session id");
    let workspaces = crate::headless::list_workspaces(&endpoint, session_id)
      .expect("read pre-attached Workspaces");
    let review = workspaces
      .iter()
      .find(|workspace| workspace.name == "review")
      .expect("pre-attached Workspace")
      .id
      .clone();
    crate::headless::run(
      endpoint.clone(),
      crate::headless::ScriptInput::Source(format!(
        "assert(#cmd.tab.list({{ workspace = {review:?} }}) == 2)"
      )),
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
  fn wheel_is_forwarded_to_pty_only_when_the_app_enabled_mouse_reporting() {
    use crossterm::event::{
      Event,
      KeyModifiers,
      MouseButton,
      MouseEvent,
      MouseEventKind,
    };
    use ratatui::layout::Rect;

    let config = lua::load_config("").expect("default config");
    let viewport = Viewport {
      rows: 24,
      columns: 80,
    };
    let snapshot = SessionSnapshot {
      id: 1,
      number: "1".to_owned(),
      workspaces: vec![WorkspaceSnapshot {
        id: 1,
        name: "main".to_owned(),
        explicit_name: None,
        working_directory: std::path::PathBuf::from("."),
        tabs: vec![TabSnapshot {
          id: 1,
          name: "1".to_owned(),
          index: 1,
          process: Some("shell".to_owned()),
          directory: None,
          exit_code: None,
          program_status: None,
        }],
        active_tab_id: 1,
        previous_tab_id: None,
      }],
      active_workspace_id: 1,
      previous_workspace_id: None,
    };
    let terminal = TerminalSnapshot {
      tab_id: 1,
      rows: 24,
      columns: 80,
      // Enable button reporting with SGR encoding, as a full-screen app would.
      bytes: b"\x1b[?1000h\x1b[?1006h".to_vec(),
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

    let options = config.lua.sync_options().expect("ui options");
    let pane = crate::ui::layout(Rect::new(0, 0, 80, 24), &options).pane;
    let wheel_up = |column: u16, row: u16| {
      Event::Mouse(MouseEvent {
        kind: MouseEventKind::ScrollUp,
        column,
        row,
        modifiers: KeyModifiers::NONE,
      })
    };

    handle_input(wheel_up(pane.x + 4, pane.y + 2), &mut context).expect("forward wheel");
    assert!(matches!(
      receiver.try_recv(),
      Ok(ClientMessage::Request {
        request: ClientRequest::Input(bytes),
        ..
      }) if bytes == b"\x1b[<64;5;3M"
    ));

    handle_input(
      Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: pane.x + 4,
        row: pane.y + 2,
        modifiers: KeyModifiers::NONE,
      }),
      &mut context,
    )
    .expect("forward press");
    assert!(matches!(
      receiver.try_recv(),
      Ok(ClientMessage::Request {
        request: ClientRequest::Input(bytes),
        ..
      }) if bytes == b"\x1b[<0;5;3M"
    ));

    handle_input(wheel_up(pane.x + pane.width, pane.y), &mut context)
      .expect("ignore pointer outside the pane");
    assert!(receiver.try_recv().is_err());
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
      id: 1,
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
            index: 1,
            process: Some("shell".to_owned()),
            directory: None,
            exit_code: None,
            program_status: None,
          },
          TabSnapshot {
            id: 2,
            name: "2".to_owned(),
            index: 2,
            process: Some("shell-two".to_owned()),
            directory: None,
            exit_code: None,
            program_status: None,
          },
        ],
        active_tab_id: 1,
        previous_tab_id: None,
      }],
      active_workspace_id: 1,
      previous_workspace_id: None,
    };
    let terminal = TerminalSnapshot {
      tab_id: 1,
      rows: 24,
      columns: 80,
      bytes: Vec::new(),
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
  fn swapped_tab_indices_emit_tab_index_changed_for_both_tabs() {
    let tab = |id: u64, index: usize| zmux::protocol::TabSnapshot {
      id,
      name: id.to_string(),
      index,
      process: None,
      directory: None,
      exit_code: None,
      program_status: None,
    };
    let session = |tabs: Vec<zmux::protocol::TabSnapshot>| SessionSnapshot {
      id: 1,
      number: "main".to_owned(),
      workspaces: vec![WorkspaceSnapshot {
        id: 1,
        name: "main".to_owned(),
        explicit_name: None,
        working_directory: std::path::PathBuf::from("."),
        tabs,
        active_tab_id: 10,
        previous_tab_id: None,
      }],
      active_workspace_id: 1,
      previous_workspace_id: None,
    };
    let old = session(vec![tab(10, 1), tab(11, 2)]);
    let new = session(vec![tab(11, 1), tab(10, 2)]);

    let changed: Vec<_> = diff_session_state(&old, &new)
      .into_iter()
      .filter(|event| event.name == "TabIndexChanged")
      .map(|event| (event.tab_id, event.previous_index, event.index))
      .collect();

    assert_eq!(changed, vec![(Some(11), Some(2), Some(1)), (Some(10), Some(1), Some(2)),]);
  }

  #[test]
  fn selection_snapshot_retains_existing_terminal_parsers_and_removes_closed_tabs() {
    let snapshot = |active_tab_id| SessionSnapshot {
      id: 1,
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
            index: 1,
            process: Some("first".to_owned()),
            directory: None,
            exit_code: None,
            program_status: None,
          },
          TabSnapshot {
            id: 2,
            name: "2".to_owned(),
            index: 2,
            process: Some("second".to_owned()),
            directory: None,
            exit_code: None,
            program_status: None,
          },
        ],
        active_tab_id,
        previous_tab_id: None,
      }],
      active_workspace_id: 1,
      previous_workspace_id: None,
    };
    let terminal = |tab_id| TerminalSnapshot {
      tab_id,
      rows: 24,
      columns: 80,
      bytes: Vec::new(),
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
      exit_code: None,
    });

    assert_eq!(view.emulator.size(), (40, 120));
  }
}
