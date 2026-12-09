use std::{
  collections::{
    HashMap,
    HashSet,
  },
  hash::{
    BuildHasher,
    Hasher,
    RandomState,
  },
  io,
  path::PathBuf,
  sync::{
    Arc,
    atomic::{
      AtomicBool,
      Ordering,
    },
    mpsc::{
      self,
      Receiver,
      Sender,
    },
  },
  thread,
  time::{
    Duration,
    Instant,
  },
};

use interprocess::local_socket::prelude::*;
use zmux::{
  domain::{
    LastOutcome,
    Session,
    SessionName,
    SessionTabCloseOutcome,
    TabId,
    Workspace,
    WorkspaceId,
  },
  protocol::{
    AdminRequest,
    AdminResponse,
    ClientHello,
    ClientMessage,
    ClientRequest,
    HeadlessHello,
    HeadlessRequest,
    HeadlessResult,
    HeadlessSession,
    HeadlessTab,
    HeadlessWorkspace,
    ProgramStatus,
    ProgramStatusState,
    ServerMessage,
    SessionSnapshot,
    SessionSummary,
    TabSnapshot as WireTabSnapshot,
    TerminalSnapshot,
    Viewport,
    WorkspaceSnapshot,
    read_frame,
    write_frame,
  },
  transport::{
    self,
    Endpoint,
  },
};

use crate::{
  events::AppEvent,
  pane::{
    Pane,
    PendingText,
  },
  trace::Trace,
};

const PROCESS_POLL_INTERVAL: Duration = Duration::from_millis(100);
/// Maximum exited command Tabs retained per Workspace (FIFO eviction).
/// Shell Tabs still close immediately on exit; only command Tabs are
/// retained so their output and exit code can be inspected afterwards.
pub(crate) const MAX_EXITED_TABS_PER_WORKSPACE: usize = 10;

struct ServerTab {
  id: TabId,
  name: Option<String>,
  pane: Pane,
  process: Option<String>,
  directory: Option<PathBuf>,
  exit_code: Option<u32>,
  /// Command Tabs are retained after exit; shell Tabs close immediately.
  retained_on_exit: bool,
  program_status: Option<ProgramStatus>,
}

#[derive(Clone)]
struct ShellConfig {
  executable: std::path::PathBuf,
  environment: Vec<(std::ffi::OsString, std::ffi::OsString)>,
}

struct ServerSession {
  id: u64,
  model: Session,
  tabs: HashMap<TabId, ServerTab>,
  clients: HashSet<u64>,
  last_pty_size: Viewport,
  shell: ShellConfig,
  /// Whether attached Clients forward clipboard writes as OSC 52; PTY
  /// emulators advertise it to applications when true.
  osc52_forwarding: bool,
}

struct ClientConnection {
  session_name: String,
  viewport: Viewport,
  sender: Sender<ServerMessage>,
}

struct HeadlessConnection {
  working_directory: PathBuf,
  shell: ShellConfig,
  sender: Sender<ServerMessage>,
}

enum ServerEvent {
  Connected {
    client_id: u64,
    hello: ClientHello,
    sender: Sender<ServerMessage>,
  },
  Admin {
    request: AdminRequest,
    sender: Sender<ServerMessage>,
  },
  HeadlessConnected {
    connection_id: u64,
    hello: HeadlessHello,
    sender: Sender<ServerMessage>,
  },
  HeadlessRequest {
    connection_id: u64,
    id: u64,
    request: HeadlessRequest,
  },
  Request {
    client_id: u64,
    id: u64,
    request: ClientRequest,
  },
  Disconnected(u64),
  PtyOutput {
    tab_id: u64,
    bytes: Vec<u8>,
  },
}

pub fn run(endpoint: Endpoint) -> Result<(), Box<dyn std::error::Error>> {
  let trace = Trace::from_environment();
  trace.operation("server", "starting");
  let listener = transport::bind(&endpoint)?;
  let (events, receiver) = mpsc::channel();
  let (pty_events, pty_receiver) = mpsc::channel();
  forward_pty_events(pty_receiver, events.clone())?;
  let stop_accepting = Arc::new(AtomicBool::new(false));
  let accept_thread =
    accept_connections(listener, events.clone(), stop_accepting.clone(), trace.clone())?;

  let mut server = ServerState::new(pty_events, trace.clone());
  // Poll process exits on a timer, not only when idle: a client polling
  // Tab state continuously must not starve exit detection.
  let mut last_poll = Instant::now();
  loop {
    match receiver.recv_timeout(PROCESS_POLL_INTERVAL) {
      Ok(event) => {
        server.handle_event(event)?;
        if last_poll.elapsed() >= PROCESS_POLL_INTERVAL {
          server.poll_processes()?;
          last_poll = Instant::now();
        }
      }
      Err(mpsc::RecvTimeoutError::Timeout) => {
        server.poll_processes()?;
        last_poll = Instant::now();
      }
      Err(mpsc::RecvTimeoutError::Disconnected) => break,
    }
    if server.should_stop {
      break;
    }
  }
  stop_accepting.store(true, Ordering::SeqCst);
  let _ = transport::connect(&endpoint);
  let _ = accept_thread.join();
  trace.operation("server", "stopped");
  Ok(())
}

fn accept_connections(
  listener: LocalSocketListener,
  events: Sender<ServerEvent>,
  stop: Arc<AtomicBool>,
  trace: Trace,
) -> io::Result<thread::JoinHandle<()>> {
  thread::Builder::new()
    .name("zmux-ipc-accept".to_owned())
    .spawn(move || {
      let mut next_client_id = 1_u64;
      while !stop.load(Ordering::SeqCst) {
        match transport::accept(&listener) {
          Ok(_stream) if stop.load(Ordering::SeqCst) => break,
          Ok(stream) => {
            let client_id = next_client_id;
            next_client_id = next_client_id.saturating_add(1);
            if let Err(error) = spawn_connection(stream, client_id, events.clone()) {
              trace.error("server.connection", &error);
              continue;
            }
            trace.operation("server.connection", &format!("accepted client_id={client_id}"));
          }
          Err(_) if stop.load(Ordering::SeqCst) => break,
          Err(error) => trace.error("server.accept", &error),
        }
      }
    })
}

fn spawn_connection(
  stream: LocalSocketStream,
  client_id: u64,
  events: Sender<ServerEvent>,
) -> io::Result<()> {
  let stream = Arc::new(stream);
  let reader_stream = Arc::clone(&stream);
  let (to_client, outgoing) = mpsc::channel::<ServerMessage>();
  thread::Builder::new()
    .name(format!("zmux-ipc-writer-{client_id}"))
    .spawn(move || {
      let mut writer = &*stream;
      while let Ok(message) = outgoing.recv() {
        if write_frame(&mut writer, &message).is_err() {
          break;
        }
      }
    })?;

  thread::Builder::new()
    .name(format!("zmux-ipc-reader-{client_id}"))
    .spawn(move || {
      let mut reader = &*reader_stream;
      let first_message = match read_frame::<_, ClientMessage>(&mut reader) {
        Ok(message) => message,
        Err(_) => return,
      };
      let hello = match first_message {
        ClientMessage::Hello(hello) => hello,
        ClientMessage::Admin(request) => {
          let _ = events.send(ServerEvent::Admin {
            request,
            sender: to_client,
          });
          return;
        }
        ClientMessage::HeadlessHello(hello) => {
          if hello.protocol_version != zmux::protocol::PROTOCOL_VERSION {
            let _ = to_client.send(ServerMessage::HelloRejected {
              reason: format!(
                "protocol version mismatch: client {}, server {}",
                hello.protocol_version,
                zmux::protocol::PROTOCOL_VERSION
              ),
            });
            return;
          }
          let _ = events.send(ServerEvent::HeadlessConnected {
            connection_id: client_id,
            hello,
            sender: to_client.clone(),
          });
          while let Ok(ClientMessage::HeadlessRequest { id, request }) =
            read_frame::<_, ClientMessage>(&mut reader)
          {
            if events
              .send(ServerEvent::HeadlessRequest {
                connection_id: client_id,
                id,
                request,
              })
              .is_err()
            {
              break;
            }
          }
          let _ = events.send(ServerEvent::Disconnected(client_id));
          return;
        }
        ClientMessage::Request { .. } | ClientMessage::HeadlessRequest { .. } => return,
      };
      if events
        .send(ServerEvent::Connected {
          client_id,
          hello,
          sender: to_client.clone(),
        })
        .is_err()
      {
        return;
      }
      while let Ok(ClientMessage::Request { id, request }) =
        read_frame::<_, ClientMessage>(&mut reader)
      {
        if events
          .send(ServerEvent::Request {
            client_id,
            id,
            request,
          })
          .is_err()
        {
          break;
        }
      }
      let _ = events.send(ServerEvent::Disconnected(client_id));
    })?;
  Ok(())
}

fn forward_pty_events(receiver: Receiver<AppEvent>, events: Sender<ServerEvent>) -> io::Result<()> {
  thread::Builder::new()
    .name("zmux-pty-events".to_owned())
    .spawn(move || {
      while let Ok(AppEvent::PtyOutput { tab_id, bytes }) = receiver.recv() {
        if events
          .send(ServerEvent::PtyOutput { tab_id, bytes })
          .is_err()
        {
          break;
        }
      }
    })?;
  Ok(())
}

struct ServerState {
  sessions: Vec<ServerSession>,
  clients: HashMap<u64, ClientConnection>,
  headless: HashMap<u64, HeadlessConnection>,
  /// Shared counter for Session, Workspace, and Tab identifiers.
  next_runtime_id: u64,
  pty_events: Sender<AppEvent>,
  /// Text accepted for Tab PTYs but not yet written, shared by every Session.
  pending_text: PendingText,
  trace: Trace,
  should_stop: bool,
  has_received_client: bool,
}

impl ServerState {
  fn new(pty_events: Sender<AppEvent>, trace: Trace) -> Self {
    Self {
      sessions: Vec::new(),
      clients: HashMap::new(),
      headless: HashMap::new(),
      next_runtime_id: runtime_id_base(),
      pty_events,
      pending_text: PendingText::default(),
      trace,
      should_stop: false,
      has_received_client: false,
    }
  }

  fn handle_event(&mut self, event: ServerEvent) -> Result<(), Box<dyn std::error::Error>> {
    match event {
      ServerEvent::Connected {
        client_id,
        hello,
        sender,
      } => self.connect_client(client_id, hello, sender)?,
      ServerEvent::Admin { request, sender } => self.handle_admin(request, sender)?,
      ServerEvent::HeadlessConnected {
        connection_id,
        hello,
        sender,
      } => {
        self.headless.insert(connection_id, HeadlessConnection {
          working_directory: hello.working_directory,
          shell: ShellConfig {
            executable: hello.shell,
            environment: hello.environment,
          },
          sender,
        });
      }
      ServerEvent::HeadlessRequest {
        connection_id,
        id,
        request,
      } => {
        self.handle_headless_request(connection_id, id, request)?;
      }
      ServerEvent::Request {
        client_id,
        id,
        request,
      } => self.handle_request(client_id, id, request)?,
      ServerEvent::Disconnected(client_id) => {
        self.headless.remove(&client_id);
        self.disconnect_client(client_id)?;
      }
      ServerEvent::PtyOutput { tab_id, bytes } => self.handle_pty_output(tab_id, bytes),
    }
    if self.has_received_client && self.sessions.is_empty() {
      self.should_stop = true;
    }
    Ok(())
  }

  fn handle_admin(
    &mut self,
    request: AdminRequest,
    sender: Sender<ServerMessage>,
  ) -> Result<(), Box<dyn std::error::Error>> {
    let result = match request {
      AdminRequest::ListSessions => {
        let sessions = self
          .sessions
          .iter()
          .map(|session| SessionSummary {
            number: session.model.name().get().to_owned(),
            clients: session.clients.len(),
            workspaces: session.model.workspaces().len(),
            tabs: session.tabs.len(),
          })
          .collect();
        Ok(AdminResponse::Sessions(sessions))
      }
      AdminRequest::Status => Ok(AdminResponse::Status {
        running: true,
        sessions: self.sessions.len(),
      }),
      AdminRequest::KillSession(name) => self
        .close_session(&name)
        .map(|()| AdminResponse::Success)
        .map_err(|error| error.to_string()),
      AdminRequest::PrepareSession {
        session_name,
        create_if_missing,
        fail_if_exists,
        working_directory,
        shell,
        environment,
        viewport,
      } => {
        let existing = session_name.as_deref().and_then(|name| {
          self
            .sessions
            .iter()
            .find(|session| session.model.name().get() == name)
            .map(|session| session.model.name().get().to_owned())
        });
        if let Some(name) = existing {
          if fail_if_exists {
            Err(format!("Session {name} already exists"))
          } else {
            Ok(AdminResponse::SessionReady {
              name,
              created: false,
            })
          }
        } else if !create_if_missing {
          Err(session_name.map_or_else(
            || "a Session name is required".to_owned(),
            |name| format!("Session {name} does not exist"),
          ))
        } else {
          self
            .create_session(
              session_name.unwrap_or_default(),
              &working_directory,
              &shell,
              &environment,
              viewport,
              None,
            )
            .map(|name| AdminResponse::SessionReady {
              name,
              created: true,
            })
            .map_err(|error| error.to_string())
        }
      }
      AdminRequest::StopServer => {
        self.stop_server();
        Ok(AdminResponse::Success)
      }
    };
    sender.send(ServerMessage::AdminResult {
      result: result.map_err(|error: String| error),
    })?;
    Ok(())
  }

  fn connect_client(
    &mut self,
    client_id: u64,
    hello: ClientHello,
    sender: Sender<ServerMessage>,
  ) -> Result<(), Box<dyn std::error::Error>> {
    self.has_received_client = true;
    if hello.protocol_version != zmux::protocol::PROTOCOL_VERSION {
      let _ = sender.send(ServerMessage::HelloRejected {
        reason: format!(
          "protocol version mismatch: client {}, server {}",
          hello.protocol_version,
          zmux::protocol::PROTOCOL_VERSION
        ),
      });
      return Ok(());
    }

    let session_name = if let Some(name) = hello.session_name {
      if let Some(session_name) = self
        .sessions
        .iter()
        .find(|session| session.model.name().get() == name)
        .map(|session| session.model.name().get().to_owned())
      {
        if hello.fail_if_exists {
          let _ = sender.send(ServerMessage::HelloRejected {
            reason: format!("Session {name} already exists"),
          });
          return Ok(());
        }
        session_name
      } else if hello.create_if_missing {
        match self.create_session(
          name,
          &hello.working_directory,
          &hello.shell,
          &hello.environment,
          hello.viewport,
          None,
        ) {
          Ok(session_name) => session_name,
          Err(error) => {
            let _ = sender.send(ServerMessage::HelloRejected {
              reason: error.to_string(),
            });
            return Ok(());
          }
        }
      } else {
        let _ = sender.send(ServerMessage::HelloRejected {
          reason: format!("Session {name} does not exist"),
        });
        return Ok(());
      }
    } else {
      match self.create_session(
        String::new(),
        &hello.working_directory,
        &hello.shell,
        &hello.environment,
        hello.viewport,
        None,
      ) {
        Ok(name) => name,
        Err(error) => {
          let _ = sender.send(ServerMessage::HelloRejected {
            reason: error.to_string(),
          });
          return Ok(());
        }
      }
    };

    self.clients.insert(client_id, ClientConnection {
      session_name: session_name.clone(),
      viewport: sanitize_viewport(hello.viewport),
      sender: sender.clone(),
    });
    if let Some(session) = self.session_mut(&session_name) {
      session.clients.insert(client_id);
      if osc52_forwarding(&hello.environment) && !session.osc52_forwarding {
        session.osc52_forwarding = true;
        for tab in session.tabs.values_mut() {
          tab.pane.set_osc52_advertised(true);
        }
      }
    }
    let previous_size = self
      .session(&session_name)
      .map(|session| session.last_pty_size);
    self.resize_session(&session_name)?;
    let pty_size_changed = self
      .session(&session_name)
      .is_some_and(|session| Some(session.last_pty_size) != previous_size);

    sender.send(ServerMessage::HelloAccepted {
      client_id,
      session_name: session_name.clone(),
    })?;
    let Some(session) = self.session(&session_name) else {
      return Ok(());
    };
    sender.send(ServerMessage::InitialState {
      session: session.snapshot(),
      terminals: session.terminal_snapshots(),
    })?;
    if pty_size_changed {
      let _ = self.broadcast_state(&session_name);
    }
    Ok(())
  }

  fn create_session(
    &mut self,
    name: String,
    working_directory: &std::path::Path,
    shell: &std::path::Path,
    environment: &[(std::ffi::OsString, std::ffi::OsString)],
    size: Viewport,
    workspace_name: Option<String>,
  ) -> Result<String, Box<dyn std::error::Error>> {
    if name.contains(':') {
      return Err("names must not contain ':'".into());
    }
    if !working_directory.is_dir() {
      return Err(
        format!("working directory does not exist: {}", working_directory.display()).into(),
      );
    }
    let name = if name.is_empty() {
      self.next_session_name(working_directory)
    } else {
      name
    };
    if self
      .sessions
      .iter()
      .any(|session| session.model.name().get() == name)
    {
      return Err(format!("Session {name} already exists").into());
    }
    let session_id = self.allocate_runtime_id()?;
    let workspace_id = WorkspaceId::new(self.allocate_workspace_id()?);
    let tab_id = TabId::new(self.allocate_tab_id()?);
    let pty_size = sanitize_viewport(size);
    let forwarding = osc52_forwarding(environment);
    let tab_env = tab_environment(environment, session_id, workspace_id.get(), tab_id.get());
    let mut pane = Pane::shell(
      pty_size.rows,
      pty_size.columns,
      tab_id.get(),
      working_directory,
      shell,
      &tab_env,
      self.pty_events.clone(),
      self.trace.clone(),
    )?;
    pane.set_osc52_advertised(forwarding);
    let mut workspace =
      Workspace::new(workspace_id, working_directory.to_path_buf(), workspace_name);
    workspace.add_tab(tab_id);
    let model = Session::try_new(SessionName::new(name.clone()), workspace)?;
    let process = pane.foreground_process_name();
    let directory = pane.foreground_directory();
    let mut tabs = HashMap::new();
    tabs.insert(tab_id, ServerTab {
      id: tab_id,
      name: None,
      pane,
      process,
      directory,
      exit_code: None,
      retained_on_exit: false,
      program_status: None,
    });
    self.sessions.push(ServerSession {
      id: session_id,
      model,
      tabs,
      clients: HashSet::new(),
      last_pty_size: pty_size,
      shell: ShellConfig {
        executable: shell.to_owned(),
        environment: environment.to_owned(),
      },
      osc52_forwarding: forwarding,
    });
    Ok(name)
  }

  fn handle_request(
    &mut self,
    client_id: u64,
    request_id: u64,
    request: ClientRequest,
  ) -> Result<(), Box<dyn std::error::Error>> {
    let Some(connection) = self.clients.get(&client_id) else {
      return Ok(());
    };
    let session_name = connection.session_name.clone();
    let request_label = match &request {
      ClientRequest::Input(_) => "input",
      ClientRequest::ListSessions => "list-sessions",
      ClientRequest::SwitchSession(_) => "switch-session",
      ClientRequest::CreateSession { .. } => "create-session",
      ClientRequest::Resize(_) => "resize",
      ClientRequest::NewTab { .. } => "new-tab",
      ClientRequest::SelectTabById(_) => "select-tab-by-id",
      ClientRequest::SwitchSessionById(_) => "switch-session-by-id",
      ClientRequest::CloseTab { .. } => "close-tab",
      ClientRequest::SelectTab(_) => "select-tab",
      ClientRequest::CreateWorkspace { .. } => "create-workspace",
      ClientRequest::EditWorkspace { .. } => "edit-workspace",
      ClientRequest::SelectWorkspace(_) => "select-workspace",
      ClientRequest::CloseWorkspace { .. } => "close-workspace",
      ClientRequest::RenameTab { .. } => "rename-tab",
      ClientRequest::MoveTab { .. } => "move-tab",
      ClientRequest::RenameSession { .. } => "rename-session",
      ClientRequest::SendTab { .. } => "send-tab",
      ClientRequest::SendTabKey { .. } => "send-tab-key",
      ClientRequest::LastTab => "last-tab",
      ClientRequest::LastWorkspace => "last-workspace",
      ClientRequest::SwitchLastSession { .. } => "switch-last-session",
      ClientRequest::Detach => "detach",
      ClientRequest::KillSession { .. } => "kill-session",
      ClientRequest::StopServer => "stop-server",
    };
    let log_operation = !matches!(
      &request,
      ClientRequest::Input(_) | ClientRequest::Resize(_) | ClientRequest::ListSessions
    );
    let request_started = Instant::now();
    self.trace.mark(&format!(
      "server-request-start client_id={client_id} request_id={request_id} type={request_label}"
    ));
    let mut detach = false;
    let mut created: Option<String> = None;
    let result = match request {
      ClientRequest::Input(bytes) => self.send_input(&session_name, &bytes),
      ClientRequest::ListSessions => {
        let sessions = self.session_summaries();
        if let Some(connection) = self.clients.get(&client_id) {
          connection
            .sender
            .send(ServerMessage::SessionList { sessions })
            .map_err(|error| error.to_string())?;
        }
        Ok(())
      }
      ClientRequest::SwitchSession(name) => self.switch_client_session(client_id, &name),
      ClientRequest::CreateSession {
        name,
        working_directory,
        workspace_name,
      } => self
        .create_and_switch_client_session(client_id, name, working_directory, workspace_name)
        .map(|session_id| created = Some(session_id.to_string())),
      ClientRequest::Resize(viewport) => {
        if let Some(connection) = self.clients.get_mut(&client_id) {
          connection.viewport = sanitize_viewport(viewport);
        }
        self
          .resize_session(&session_name)
          .map_err(|error| error.to_string())
          .and_then(|()| self.broadcast_state(&session_name))
      }
      ClientRequest::NewTab {
        workspace_id,
        name,
        command,
        focus,
      } => {
        let (target, workspace) = match workspace_id {
          Some(id) => {
            let (target, workspace) = self
              .workspace_location(id)
              .ok_or_else(|| format!("Workspace {id} does not exist"))?;
            (target, Some(workspace))
          }
          None => (session_name.clone(), None),
        };
        self
          .create_tab(&target, workspace, name, command, focus)
          .map(|tab_id| created = Some(tab_id.get().to_string()))
      }
      ClientRequest::CloseTab { id } => match id {
        Some(id) => {
          let (target, _, tab) = self
            .tab_location(id)
            .ok_or_else(|| format!("Tab {id} does not exist"))?;
          self.close_tab(&target, tab)
        }
        None => self.close_active_tab(&session_name),
      },
      ClientRequest::SelectTab(index) => self.select_tab(&session_name, index),
      ClientRequest::SelectTabById(id) => self.select_tab_by_id(&session_name, id),
      ClientRequest::SwitchSessionById(id) => {
        let target = self
          .sessions
          .iter()
          .find(|session| session.id == id)
          .map(|session| session.model.name().get().to_owned())
          .ok_or_else(|| format!("Session {id} does not exist"))?;
        self.switch_client_session(client_id, &target)
      }
      ClientRequest::CreateWorkspace {
        session_id,
        working_directory,
        name,
        focus,
      } => {
        let target = match session_id {
          Some(id) => self
            .session_name_for_id(id)
            .ok_or_else(|| format!("Session {id} does not exist"))?,
          None => session_name.clone(),
        };
        self
          .create_workspace(&target, working_directory, name, focus)
          .map(|workspace_id| created = Some(workspace_id.get().to_string()))
      }
      ClientRequest::EditWorkspace {
        id,
        working_directory,
        name,
      } => {
        let id = match id {
          Some(id) => id,
          None => self
            .session(&session_name)
            .and_then(|session| session.model.active_workspace_id())
            .map(WorkspaceId::get)
            .ok_or_else(|| "Session has no active Workspace".to_owned())?,
        };
        self.edit_workspace(&session_name, id, working_directory, name)
      }
      ClientRequest::SelectWorkspace(id) => self.select_workspace(&session_name, id),
      ClientRequest::RenameTab { id, name } => self.rename_tab(&session_name, id, name),
      ClientRequest::MoveTab { id, index } => self.move_tab(&session_name, id, index),
      ClientRequest::RenameSession { id, name } => {
        let target = match id {
          Some(id) => self
            .session_name_for_id(id)
            .ok_or_else(|| format!("Session {id} does not exist"))?,
          None => session_name.clone(),
        };
        self.rename_session(&target, name)
      }
      ClientRequest::CloseWorkspace { id } => match id {
        Some(id) => {
          let (target, workspace) = self
            .workspace_location(id)
            .ok_or_else(|| format!("Workspace {id} does not exist"))?;
          self.close_workspace_by_id(&target, workspace)
        }
        None => self.close_active_workspace(&session_name),
      },
      ClientRequest::SendTab { id, text } => self.send_tab_request(client_id, id, &text),
      ClientRequest::SendTabKey { id, keys } => {
        let text = crate::pane::encode_key_presses(&keys)?;
        self.send_tab_request(client_id, id, &text)
      }
      ClientRequest::LastTab => self.last_tab_request(client_id, &session_name),
      ClientRequest::LastWorkspace => self.last_workspace_request(client_id, &session_name),
      ClientRequest::SwitchLastSession { session_id } => {
        self.switch_last_session_request(client_id, session_id)
      }
      ClientRequest::Detach => {
        detach = true;
        Ok(())
      }
      ClientRequest::KillSession { id } => {
        let target = match id {
          Some(id) => self
            .session_name_for_id(id)
            .ok_or_else(|| format!("Session {id} does not exist"))?,
          None => session_name.clone(),
        };
        self.close_session(&target)?;
        Ok(())
      }
      ClientRequest::StopServer => {
        self.stop_server();
        Ok(())
      }
    };

    if let Some(connection) = self.clients.get(&client_id) {
      if let (Some(created), Ok(())) = (&created, &result) {
        let _ = connection.sender.send(ServerMessage::Created {
          id: request_id,
          created: created.clone(),
        });
      }
      let _ = connection.sender.send(ServerMessage::Reply {
        id: request_id,
        result: result.clone(),
      });
    }
    match &result {
      Ok(()) if log_operation => self
        .trace
        .operation("server.request", &format!("client_id={client_id} operation={request_label}")),
      Err(error) => self
        .trace
        .error("server.request", &io::Error::other(error.clone())),
      _ => {}
    }
    self.trace.duration(
      "server-request-complete",
      request_started.elapsed(),
      &format!(
        "client_id={client_id} request_id={request_id} type={request_label} result={}",
        if result.is_ok() { "ok" } else { "error" }
      ),
    );
    if detach {
      if let Some(connection) = self.clients.get(&client_id) {
        let _ = connection.sender.send(ServerMessage::Detached);
      }
      self.disconnect_client(client_id)?;
    }
    if self.sessions.is_empty() {
      self.should_stop = true;
    }
    Ok(())
  }

  fn send_input(&mut self, number: &str, bytes: &[u8]) -> Result<(), String> {
    let session = self
      .session_mut(number)
      .ok_or_else(|| "Session no longer exists".to_owned())?;
    let tab_id = session
      .model
      .active_tab()
      .ok_or_else(|| "Session has no active Tab".to_owned())?;
    session
      .tabs
      .get_mut(&tab_id)
      .ok_or_else(|| "active Tab process is unavailable".to_owned())?
      .pane
      .send(bytes)
      .map_err(|error| error.to_string())
  }

  fn create_tab(
    &mut self,
    number: &str,
    workspace_id: Option<WorkspaceId>,
    name: Option<String>,
    command: Option<Vec<String>>,
    focus: bool,
  ) -> Result<TabId, String> {
    if let Some(argv) = &command {
      if argv.is_empty() || argv[0].is_empty() {
        return Err("command requires a program name".to_owned());
      }
    }
    let (session_id, target_workspace_id, working_directory, pty_size, shell) = {
      let session = self
        .session(number)
        .ok_or_else(|| "Session no longer exists".to_owned())?;
      let workspace = match workspace_id {
        Some(id) => session
          .model
          .workspaces()
          .iter()
          .find(|workspace| workspace.id() == id),
        None => session.model.active_workspace(),
      }
      .ok_or_else(|| "Session has no target Workspace".to_owned())?;
      (
        session.id,
        workspace.id(),
        workspace.working_directory().to_path_buf(),
        session.last_pty_size,
        session.shell.clone(),
      )
    };
    let id = TabId::new(self.allocate_tab_id().map_err(|error| error.to_string())?);
    let environment =
      tab_environment(&shell.environment, session_id, target_workspace_id.get(), id.get());
    let mut pane = match &command {
      Some(argv) => Pane::command(
        pty_size.rows,
        pty_size.columns,
        id.get(),
        &working_directory,
        argv,
        &environment,
        self.pty_events.clone(),
        self.trace.clone(),
      ),
      None => Pane::shell(
        pty_size.rows,
        pty_size.columns,
        id.get(),
        &working_directory,
        &shell.executable,
        &environment,
        self.pty_events.clone(),
        self.trace.clone(),
      ),
    }
    .map_err(|error| error.to_string())?;
    pane.set_osc52_advertised(osc52_forwarding(&shell.environment));
    let session = self
      .session_mut(number)
      .ok_or_else(|| "Session no longer exists".to_owned())?;
    let target_workspace = workspace_id.or_else(|| {
      session
        .model
        .active_workspace()
        .map(|workspace| workspace.id())
    });
    let added = target_workspace
      .and_then(|workspace_id| {
        session
          .model
          .workspace_mut(workspace_id)
          .map(|workspace| workspace.add_tab_with_focus(id, focus))
      })
      .unwrap_or(false);
    if !added {
      return Err("could not add Tab to target Workspace".to_owned());
    }
    let process = pane.foreground_process_name();
    let directory = pane.foreground_directory();
    let retained_on_exit = command.is_some();
    session.tabs.insert(id, ServerTab {
      id,
      name,
      pane,
      process,
      directory,
      exit_code: None,
      retained_on_exit,
      program_status: None,
    });
    self.evict_excess_exited_tabs(number);
    self.broadcast_state(number)?;
    Ok(id)
  }

  /// Evicts the oldest exited command Tabs in each Workspace beyond
  /// [`MAX_EXITED_TABS_PER_WORKSPACE`], oldest first (FIFO by exit order).
  /// Running Tabs are never evicted.
  fn evict_excess_exited_tabs(&mut self, number: &str) {
    let evicted: Vec<TabId> = {
      let Some(session) = self.session(number) else {
        return;
      };
      let mut evicted = Vec::new();
      for workspace in session.model.workspaces() {
        let mut exited: Vec<TabId> = workspace
          .tabs()
          .iter()
          .filter(|tab_id| {
            session
              .tabs
              .get(*tab_id)
              .is_some_and(|tab| tab.exit_code.is_some())
          })
          .copied()
          .collect();
        // Tab ids increase with creation, so this is FIFO by creation.
        exited.sort_by_key(|tab_id| tab_id.get());
        let excess = exited.len().saturating_sub(MAX_EXITED_TABS_PER_WORKSPACE);
        evicted.extend(exited.into_iter().take(excess));
      }
      evicted
    };
    for tab_id in evicted {
      let outcome = self.session_mut(number).map(|session| {
        let outcome = session.model.close_tab(tab_id);
        session.tabs.remove(&tab_id);
        outcome
      });
      if outcome == Some(SessionTabCloseOutcome::SessionClosed) {
        let _ = self.close_session(number);
        break;
      }
    }
  }

  fn close_active_tab(&mut self, number: &str) -> Result<(), String> {
    let tab_id = self
      .session(number)
      .and_then(|session| session.model.active_tab())
      .ok_or_else(|| "Session has no active Tab".to_owned())?;
    self.close_tab(number, tab_id)
  }

  fn close_tab(&mut self, number: &str, tab_id: TabId) -> Result<(), String> {
    let outcome = self
      .session_mut(number)
      .ok_or_else(|| "Session no longer exists".to_owned())?
      .model
      .close_tab(tab_id);
    if matches!(outcome, SessionTabCloseOutcome::NotFound) {
      return Err("Tab was not found in its Session".to_owned());
    }
    if let Some(session) = self.session_mut(number) {
      session.tabs.remove(&tab_id);
    }
    if outcome == SessionTabCloseOutcome::SessionClosed {
      return self
        .close_session(number)
        .map_err(|error| error.to_string());
    }
    self.broadcast_state(number)
  }

  fn select_tab(&mut self, number: &str, index: usize) -> Result<(), String> {
    let tab_id = self
      .session(number)
      .and_then(|session| session.model.active_workspace())
      .and_then(|workspace| workspace.tab_at_index(index))
      .ok_or_else(|| format!("Tab index {index} does not exist in the active Workspace"))?;
    self
      .session_mut(number)
      .ok_or_else(|| "Session no longer exists".to_owned())?
      .model
      .select_tab(tab_id);
    self.broadcast_selection_state(number)
  }

  fn select_tab_by_id(&mut self, number: &str, id: u64) -> Result<(), String> {
    let (workspace_id, tab_id) = self
      .session(number)
      .and_then(|session| {
        session.model.workspaces().iter().find_map(|workspace| {
          workspace
            .tabs()
            .iter()
            .find(|tab| tab.get() == id)
            .map(|tab| (workspace.id(), *tab))
        })
      })
      .ok_or_else(|| format!("Tab {id} does not exist in the Session"))?;
    let session = self
      .session_mut(number)
      .ok_or_else(|| "Session no longer exists".to_owned())?;
    session.model.select_workspace(workspace_id);
    session.model.select_tab(tab_id);
    self.broadcast_state(number)
  }

  fn move_tab(&mut self, number: &str, id: u64, index: i64) -> Result<(), String> {
    let changes = self
      .session_mut(number)
      .ok_or_else(|| "Session no longer exists".to_owned())?
      .model
      .move_tab(TabId::new(id), index)
      .map_err(|error| error.to_string())?;
    if changes.is_empty() {
      return Ok(());
    }
    self.broadcast_state(number)
  }

  fn create_workspace(
    &mut self,
    number: &str,
    working_directory: PathBuf,
    name: Option<String>,
    focus: bool,
  ) -> Result<WorkspaceId, String> {
    if let Some(name) = &name {
      Self::validate_name(name)?;
    }
    if !working_directory.is_dir() {
      return Err(format!("working directory does not exist: {}", working_directory.display()));
    }
    let (session_id, size, shell, name) = {
      let session = self
        .session(number)
        .ok_or_else(|| "Session no longer exists".to_owned())?;
      let name = name.unwrap_or_else(|| next_workspace_name(&session.model, &working_directory));
      if session
        .model
        .workspaces()
        .iter()
        .any(|workspace| workspace.name() == name)
      {
        return Err(format!("Workspace {name} already exists"));
      }
      (session.id, session.last_pty_size, session.shell.clone(), name)
    };
    let tab_id = TabId::new(self.allocate_tab_id().map_err(|error| error.to_string())?);
    let workspace_id = WorkspaceId::new(
      self
        .allocate_workspace_id()
        .map_err(|error| error.to_string())?,
    );
    let tab_env = tab_environment(&shell.environment, session_id, workspace_id.get(), tab_id.get());
    let mut pane = Pane::shell(
      size.rows,
      size.columns,
      tab_id.get(),
      &working_directory,
      &shell.executable,
      &tab_env,
      self.pty_events.clone(),
      self.trace.clone(),
    )
    .map_err(|error| error.to_string())?;
    pane.set_osc52_advertised(osc52_forwarding(&shell.environment));
    let mut workspace = Workspace::new(workspace_id, working_directory, Some(name));
    workspace.add_tab(tab_id);
    let session = self
      .session_mut(number)
      .ok_or_else(|| "Session no longer exists".to_owned())?;
    session
      .model
      .add_workspace_with_focus(workspace, focus)
      .map_err(|error| error.to_string())?;
    let process = pane.foreground_process_name();
    let directory = pane.foreground_directory();
    session.tabs.insert(tab_id, ServerTab {
      id: tab_id,
      name: None,
      pane,
      process,
      directory,
      exit_code: None,
      retained_on_exit: false,
      program_status: None,
    });
    self.broadcast_state(number)?;
    Ok(workspace_id)
  }

  fn edit_workspace(
    &mut self,
    number: &str,
    id: u64,
    working_directory: PathBuf,
    name: Option<String>,
  ) -> Result<(), String> {
    if !working_directory.is_dir() {
      return Err(format!("working directory does not exist: {}", working_directory.display()));
    }
    let workspace = self
      .session_mut(number)
      .and_then(|session| session.model.workspace_mut(WorkspaceId::new(id)))
      .ok_or_else(|| "Workspace does not exist in the Session".to_owned())?;
    workspace.set_working_directory(working_directory);
    if let Some(name) = name {
      workspace.set_name(if name.is_empty() { None } else { Some(name) });
    }
    self.broadcast_state(number)
  }

  fn rename_tab(&mut self, number: &str, id: u64, name: Option<String>) -> Result<(), String> {
    let name = name.filter(|name| !name.is_empty());
    let session = self
      .session_mut(number)
      .ok_or_else(|| "Session no longer exists".to_owned())?;
    let tab = session
      .tabs
      .get_mut(&TabId::new(id))
      .ok_or_else(|| "Tab does not exist in the Session".to_owned())?;
    if tab.name == name {
      return Ok(());
    }
    tab.name = name;
    self.broadcast_state(number)
  }

  fn rename_session(&mut self, number: &str, name: String) -> Result<(), String> {
    Self::validate_name(&name)?;
    if number != name
      && self
        .sessions
        .iter()
        .any(|session| session.model.name().get() == name)
    {
      return Err(format!("Session {name} already exists"));
    }
    let session = self
      .session_mut(number)
      .ok_or_else(|| "Session no longer exists".to_owned())?;
    session.model.set_name(SessionName::new(name.clone()));
    for client in self.clients.values_mut() {
      if client.session_name == number {
        client.session_name.clone_from(&name);
      }
    }
    self.broadcast_state(&name)
  }

  fn select_workspace(&mut self, number: &str, id: u64) -> Result<(), String> {
    if !self
      .session_mut(number)
      .is_some_and(|session| session.model.select_workspace(WorkspaceId::new(id)))
    {
      return Err("Workspace does not exist or is already active".to_owned());
    }
    self.broadcast_selection_state(number)
  }

  fn last_tab_request(&mut self, client_id: u64, number: &str) -> Result<(), String> {
    let workspace_id = self
      .session(number)
      .and_then(|session| session.model.active_workspace_id())
      .ok_or_else(|| "Workspace no longer exists".to_owned())?;
    let warning = self.focus_last_tab(number, workspace_id)?;
    self.send_warning(client_id, warning)
  }

  fn last_workspace_request(&mut self, client_id: u64, number: &str) -> Result<(), String> {
    let warning = self.focus_last_workspace(number)?;
    self.send_warning(client_id, warning)
  }

  fn switch_last_session_request(&mut self, client_id: u64, session_id: u64) -> Result<(), String> {
    let target = self
      .sessions
      .iter()
      .find(|session| session.id == session_id)
      .map(|session| session.model.name().get().to_owned());
    let warning = match target {
      Some(target) => {
        self.switch_client_session(client_id, &target)?;
        None
      }
      None => Some("The previous Session no longer exists".to_owned()),
    };
    self.send_warning(client_id, warning)
  }

  /// Focuses the previous Tab in a Workspace.
  ///
  /// Returns a warning message when focus is unchanged.
  fn focus_last_tab(
    &mut self,
    number: &str,
    workspace_id: WorkspaceId,
  ) -> Result<Option<String>, String> {
    let outcome = self
      .session_mut(number)
      .ok_or_else(|| "Session no longer exists".to_owned())?
      .model
      .workspace_mut(workspace_id)
      .ok_or_else(|| "Workspace does not exist".to_owned())?
      .last_tab();
    let warning = match outcome {
      LastOutcome::Switched(_) => None,
      LastOutcome::NoPrevious => Some("No previous Tab in this Workspace".to_owned()),
      LastOutcome::PreviousRemoved => Some("The previous Tab was removed".to_owned()),
    };
    if warning.is_none() {
      self.broadcast_selection_state(number)?;
    }
    Ok(warning)
  }

  /// Focuses the previous Workspace in a Session.
  ///
  /// Returns a warning message when focus is unchanged.
  fn focus_last_workspace(&mut self, number: &str) -> Result<Option<String>, String> {
    let outcome = self
      .session_mut(number)
      .ok_or_else(|| "Session no longer exists".to_owned())?
      .model
      .last_workspace();
    let warning = match outcome {
      LastOutcome::Switched(_) => None,
      LastOutcome::NoPrevious => Some("No previous Workspace in this Session".to_owned()),
      LastOutcome::PreviousRemoved => Some("The previous Workspace was removed".to_owned()),
    };
    if warning.is_none() {
      self.broadcast_selection_state(number)?;
    }
    Ok(warning)
  }

  /// Sends a no-change warning to the Client that issued the request.
  fn send_warning(&self, client_id: u64, warning: Option<String>) -> Result<(), String> {
    let Some(message) = warning else {
      return Ok(());
    };
    if let Some(connection) = self.clients.get(&client_id) {
      connection
        .sender
        .send(ServerMessage::Warning { message })
        .map_err(|error| error.to_string())?;
    }
    Ok(())
  }

  fn close_active_workspace(&mut self, number: &str) -> Result<(), String> {
    let (workspace_id, tab_ids) = self
      .session(number)
      .and_then(|session| {
        session
          .model
          .active_workspace()
          .map(|workspace| (workspace.id(), workspace.tabs().to_vec()))
      })
      .ok_or_else(|| "Session has no active Workspace".to_owned())?;
    let outcome = self
      .session_mut(number)
      .ok_or_else(|| "Session no longer exists".to_owned())?
      .model
      .close_workspace(workspace_id);
    if matches!(outcome, SessionTabCloseOutcome::NotFound) {
      return Err("active Workspace was not found in its Session".to_owned());
    }
    if let Some(session) = self.session_mut(number) {
      for tab_id in tab_ids {
        session.tabs.remove(&tab_id);
      }
    }
    if outcome == SessionTabCloseOutcome::SessionClosed {
      return self
        .close_session(number)
        .map_err(|error| error.to_string());
    }
    self.broadcast_state(number)
  }

  /// Closes a Workspace by id, including Tabs that belong to it.
  fn close_workspace_by_id(
    &mut self,
    number: &str,
    workspace_id: WorkspaceId,
  ) -> Result<(), String> {
    let tab_ids = self
      .session(number)
      .and_then(|session| {
        session
          .model
          .workspaces()
          .iter()
          .find(|workspace| workspace.id() == workspace_id)
          .map(|workspace| workspace.tabs().to_vec())
      })
      .ok_or_else(|| "Workspace was not found in its Session".to_owned())?;
    let outcome = self
      .session_mut(number)
      .ok_or_else(|| "Session no longer exists".to_owned())?
      .model
      .close_workspace(workspace_id);
    if matches!(outcome, SessionTabCloseOutcome::NotFound) {
      return Err("Workspace was not found in its Session".to_owned());
    }
    if let Some(session) = self.session_mut(number) {
      for tab_id in tab_ids {
        session.tabs.remove(&tab_id);
      }
    }
    if outcome == SessionTabCloseOutcome::SessionClosed {
      return self
        .close_session(number)
        .map_err(|error| error.to_string());
    }
    self.broadcast_state(number)
  }

  fn session_summaries(&self) -> Vec<SessionSummary> {
    self
      .sessions
      .iter()
      .map(|session| SessionSummary {
        number: session.model.name().get().to_owned(),
        clients: session.clients.len(),
        workspaces: session.model.workspaces().len(),
        tabs: session.tabs.len(),
      })
      .collect()
  }

  fn create_and_switch_client_session(
    &mut self,
    client_id: u64,
    name: Option<String>,
    working_directory: PathBuf,
    workspace_name: Option<String>,
  ) -> Result<u64, String> {
    if let Some(name) = &name {
      Self::validate_name(name)?;
    }
    if let Some(name) = &workspace_name {
      Self::validate_name(name)?;
    }
    let (shell, environment, viewport) = {
      let connection = self
        .clients
        .get(&client_id)
        .ok_or_else(|| "Client is no longer connected".to_owned())?;
      let session = self
        .session(&connection.session_name)
        .ok_or_else(|| "Session no longer exists".to_owned())?;
      (session.shell.executable.clone(), session.shell.environment.clone(), connection.viewport)
    };
    let name = self
      .create_session(
        name.unwrap_or_default(),
        &working_directory,
        &shell,
        &environment,
        viewport,
        workspace_name,
      )
      .map_err(|error| error.to_string())?;
    self.switch_client_session(client_id, &name)?;
    self
      .session(&name)
      .map(|session| session.id)
      .ok_or_else(|| "Session was not created".to_owned())
  }

  fn switch_client_session(&mut self, client_id: u64, target: &str) -> Result<(), String> {
    let current = self
      .clients
      .get(&client_id)
      .ok_or_else(|| "Client is no longer connected".to_owned())?
      .session_name
      .clone();
    if current == target {
      return Ok(());
    }
    if self.session(target).is_none() {
      return Err(format!("Session {target} does not exist"));
    }

    if let Some(session) = self.session_mut(&current) {
      session.clients.remove(&client_id);
    }
    if let Some(connection) = self.clients.get_mut(&client_id) {
      connection.session_name = target.to_owned();
    }
    if let Some(session) = self.session_mut(target) {
      session.clients.insert(client_id);
    }

    self
      .resize_session(&current)
      .map_err(|error| error.to_string())?;
    self
      .resize_session(target)
      .map_err(|error| error.to_string())?;
    if let Some(connection) = self.clients.get(&client_id)
      && let Some(session) = self.session(target)
    {
      connection
        .sender
        .send(ServerMessage::StateChanged {
          session: session.snapshot(),
          terminals: session.terminal_snapshots(),
        })
        .map_err(|error| error.to_string())?;
    }
    self
      .broadcast_state(&current)
      .map_err(|error| error.to_string())?;
    self
      .broadcast_state(target)
      .map_err(|error| error.to_string())?;
    Ok(())
  }

  fn close_session(&mut self, number: &str) -> Result<(), Box<dyn std::error::Error>> {
    let Some(index) = self
      .sessions
      .iter()
      .position(|session| session.model.name().get() == number)
    else {
      return Ok(());
    };
    let removed = self.sessions.remove(index);
    let affected_clients: Vec<u64> = removed.clients.iter().copied().collect();
    drop(removed);

    if self.sessions.is_empty() {
      for client_id in affected_clients {
        if let Some(client) = self.clients.remove(&client_id) {
          let _ = client.sender.send(ServerMessage::SessionClosed);
        }
      }
      self.should_stop = true;
      return Ok(());
    }

    let next_index = index % self.sessions.len();
    let next_number = self.sessions[next_index].model.name().get().to_owned();
    for client_id in affected_clients {
      if let Some(client) = self.clients.get_mut(&client_id) {
        client.session_name = next_number.clone();
        self.sessions[next_index].clients.insert(client_id);
      }
    }
    self.resize_session(&next_number)?;
    self
      .broadcast_state(&next_number)
      .map_err(io::Error::other)?;
    Ok(())
  }

  fn stop_server(&mut self) {
    for client in self.clients.values() {
      let _ = client.sender.send(ServerMessage::ServerStopping);
    }
    self.clients.clear();
    self.sessions.clear();
    self.should_stop = true;
  }

  fn disconnect_client(&mut self, client_id: u64) -> Result<(), Box<dyn std::error::Error>> {
    let Some(client) = self.clients.remove(&client_id) else {
      return Ok(());
    };
    if let Some(session) = self.session_mut(&client.session_name) {
      session.clients.remove(&client_id);
    }
    let previous_size = self
      .session(&client.session_name)
      .map(|session| session.last_pty_size);
    self.resize_session(&client.session_name)?;
    if self
      .session(&client.session_name)
      .is_some_and(|session| Some(session.last_pty_size) != previous_size)
    {
      let _ = self.broadcast_state(&client.session_name);
    }
    Ok(())
  }

  fn handle_pty_output(&mut self, tab_id: u64, bytes: Vec<u8>) {
    let trace = self.trace.clone();
    let Some((number, events)) = self.sessions.iter_mut().find_map(|session| {
      let tab = session
        .tabs
        .values_mut()
        .find(|tab| tab.id.get() == tab_id)?;
      let events = match tab.pane.process_output(&bytes) {
        Ok(events) => events,
        Err(error) => {
          trace.error("server.pty_output", &error);
          return None;
        }
      };
      if let Some(report) = &events.program_status {
        tab.program_status = wire_program_status(report);
      }
      Some((session.model.name().get().to_owned(), events))
    }) else {
      return;
    };
    if let Some(session) = self.session(&number) {
      for client_id in &session.clients {
        if let Some(client) = self.clients.get(client_id) {
          let _ = client.sender.send(ServerMessage::TerminalOutput {
            tab_id,
            bytes: bytes.clone(),
          });
          for text in &events.clipboard_stores {
            let _ = client.sender.send(ServerMessage::ClipboardStore {
              tab_id,
              text: text.clone(),
            });
          }
        }
      }
    }
    if events.program_status.is_some() {
      let _ = self.broadcast_state(&number);
    }
  }

  fn poll_processes(&mut self) -> Result<(), Box<dyn std::error::Error>> {
    let mut changed_sessions = HashSet::new();
    let mut closed_tabs = Vec::new();
    let mut retained_sessions = HashSet::new();
    for session in &mut self.sessions {
      let number = session.model.name().get().to_owned();
      for tab in session.tabs.values_mut() {
        let process = tab.pane.foreground_process_name();
        let directory = tab.pane.foreground_directory();
        if tab.process != process || tab.directory != directory {
          tab.process = process;
          tab.directory = directory;
          changed_sessions.insert(number.clone());
        }
        if tab.exit_code.is_none() {
          if let Some(exit_code) = tab.pane.poll_exit()? {
            tab.exit_code = Some(exit_code);
            if tab.retained_on_exit {
              retained_sessions.insert(number.clone());
            } else {
              closed_tabs.push((number.clone(), tab.id, exit_code));
            }
          }
        }
      }
    }
    for (number, tab_id, exit_code) in closed_tabs {
      self.trace.operation(
        "server.pty",
        &format!("tab exited session={number} tab_id={} exit_code={exit_code}", tab_id.get()),
      );
      if self.session(&number).is_some() {
        self.close_tab(&number, tab_id).map_err(io::Error::other)?;
      }
    }
    for number in retained_sessions {
      self
        .trace
        .operation("server.pty", &format!("command tab exited and was retained session={number}"));
      self.evict_excess_exited_tabs(&number);
      changed_sessions.insert(number);
    }
    for number in changed_sessions {
      if self.session(&number).is_some() {
        self.broadcast_state(&number).map_err(io::Error::other)?;
      }
    }
    Ok(())
  }

  fn resize_session(&mut self, number: &str) -> io::Result<()> {
    let max_size = self.session(number).and_then(|session| {
      session
        .clients
        .iter()
        .filter_map(|client_id| self.clients.get(client_id))
        .map(|client| client.viewport)
        .reduce(|left, right| Viewport {
          rows: left.rows.max(right.rows),
          columns: left.columns.max(right.columns),
        })
    });
    let Some(size) = max_size else {
      return Ok(());
    };
    let size = sanitize_viewport(size);
    let Some(session) = self.session_mut(number) else {
      return Ok(());
    };
    if session.last_pty_size == size {
      return Ok(());
    }
    for tab in session.tabs.values_mut() {
      tab.pane.resize(size.rows, size.columns)?;
    }
    session.last_pty_size = size;
    Ok(())
  }

  fn broadcast_state(&self, number: &str) -> Result<(), String> {
    let session = self
      .session(number)
      .ok_or_else(|| "Session no longer exists".to_owned())?;
    let snapshot_started = Instant::now();
    let state = session.snapshot();
    let state_snapshot_duration = snapshot_started.elapsed();
    let terminal_snapshot_started = Instant::now();
    let terminals = session.terminal_snapshots();
    self.trace.duration(
      "server-state-snapshots",
      snapshot_started.elapsed(),
      &format!(
        "state={state_snapshot_duration:?} terminals={:?} terminal_count={}",
        terminal_snapshot_started.elapsed(),
        terminals.len()
      ),
    );
    let broadcast_started = Instant::now();
    for client_id in &session.clients {
      if let Some(client) = self.clients.get(client_id) {
        let _ = client.sender.send(ServerMessage::StateChanged {
          session: state.clone(),
          terminals: terminals.clone(),
        });
      }
    }
    self.trace.duration(
      "server-state-broadcast-queued",
      broadcast_started.elapsed(),
      &format!("clients={} terminals={}", session.clients.len(), terminals.len()),
    );
    Ok(())
  }

  fn broadcast_selection_state(&self, number: &str) -> Result<(), String> {
    let session = self
      .session(number)
      .ok_or_else(|| "Session no longer exists".to_owned())?;
    let snapshot_started = Instant::now();
    let state = session.snapshot();
    self.trace.duration(
      "server-selection-state-snapshot",
      snapshot_started.elapsed(),
      &format!("workspaces={}", state.workspaces.len()),
    );
    let broadcast_started = Instant::now();
    for client_id in &session.clients {
      if let Some(client) = self.clients.get(client_id) {
        let _ = client.sender.send(ServerMessage::StateChanged {
          session: state.clone(),
          terminals: Vec::new(),
        });
      }
    }
    self.trace.duration(
      "server-selection-state-broadcast-queued",
      broadcast_started.elapsed(),
      &format!("clients={}", session.clients.len()),
    );
    Ok(())
  }

  fn session(&self, number: &str) -> Option<&ServerSession> {
    self
      .sessions
      .iter()
      .find(|session| session.model.name().get() == number)
  }

  fn session_mut(&mut self, number: &str) -> Option<&mut ServerSession> {
    self
      .sessions
      .iter_mut()
      .find(|session| session.model.name().get() == number)
  }

  fn next_session_name(&self, working_directory: &std::path::Path) -> String {
    let used: HashSet<&str> = self
      .sessions
      .iter()
      .map(|session| session.model.name().get())
      .collect();
    let base = working_directory
      .file_name()
      .unwrap_or(working_directory.as_os_str())
      .to_string_lossy()
      .replace(':', "-");
    let base = if base.is_empty() {
      "session".to_owned()
    } else {
      base
    };
    if !used.contains(base.as_str()) {
      return base;
    }
    let mut number = 1_u64;
    loop {
      let candidate = format!("{base}{number}");
      if !used.contains(candidate.as_str()) {
        return candidate;
      }
      number = number.saturating_add(1);
    }
  }

  fn allocate_runtime_id(&mut self) -> Result<u64, io::Error> {
    allocate_id(&mut self.next_runtime_id)
  }

  fn allocate_workspace_id(&mut self) -> Result<u64, io::Error> { self.allocate_runtime_id() }

  fn allocate_tab_id(&mut self) -> Result<u64, io::Error> { self.allocate_runtime_id() }
}

impl ServerSession {
  fn snapshot(&self) -> SessionSnapshot {
    let workspaces = self
      .model
      .workspaces()
      .iter()
      .map(|workspace| WorkspaceSnapshot {
        id: workspace.id().get(),
        name: workspace.name().into_owned(),
        explicit_name: workspace.explicit_name().map(str::to_owned),
        working_directory: workspace.working_directory().to_path_buf(),
        tabs: workspace
          .tabs()
          .iter()
          .filter_map(|id| Some((self.tabs.get(id)?, workspace.index_of(*id)?)))
          .map(|(tab, index)| WireTabSnapshot {
            id: tab.id.get(),
            name: tab.name.clone().unwrap_or_default(),
            index,
            process: tab.process.clone(),
            directory: tab.directory.clone(),
            exit_code: tab.exit_code,
            program_status: tab.program_status.clone(),
          })
          .collect(),
        active_tab_id: workspace.active_tab().map_or(0, TabId::get),
        previous_tab_id: workspace.previous_tab().map(TabId::get),
      })
      .collect();
    SessionSnapshot {
      id: self.id,
      number: self.model.name().get().to_owned(),
      workspaces,
      active_workspace_id: self.model.active_workspace_id().map_or(0, WorkspaceId::get),
      previous_workspace_id: self.model.previous_workspace_id().map(WorkspaceId::get),
    }
  }

  fn terminal_snapshots(&self) -> Vec<TerminalSnapshot> {
    self
      .tabs
      .values()
      .map(|tab| {
        let (rows, columns) = tab.pane.size();
        TerminalSnapshot {
          tab_id: tab.id.get(),
          rows,
          columns,
          bytes: tab.pane.replay().to_vec(),
          exit_code: tab.exit_code,
        }
      })
      .collect()
  }
}

/// Whether the Client that supplied `environment` forwards clipboard writes
/// to the outer terminal as OSC 52, and so wants it advertised to PTY
/// applications.
fn osc52_forwarding(environment: &[(std::ffi::OsString, std::ffi::OsString)]) -> bool {
  environment
    .iter()
    .any(|(key, value)| key == zmux::protocol::OSC52_FORWARDING_ENV && value == "1")
}

/// Builds the environment for one Tab's PTY: the session's base
/// environment plus the Tab's identity (`ZMUX_SESSION`, `ZMUX_WORKSPACE`,
/// `ZMUX_TAB`) and the server's bin directory on `PATH`, so programs
/// running in the Tab can tell where they are and run `zmux` commands.
fn tab_environment(
  base: &[(std::ffi::OsString, std::ffi::OsString)],
  session_id: u64,
  workspace_id: u64,
  tab_id: u64,
) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
  use zmux::protocol::{
    BIN_DIR_ENV,
    SESSION_ENV,
    TAB_ENV,
    WORKSPACE_ENV,
  };
  let mut environment: Vec<(std::ffi::OsString, std::ffi::OsString)> = base
    .iter()
    .filter(|(key, _)| {
      *key != SESSION_ENV
        && *key != WORKSPACE_ENV
        && *key != TAB_ENV
        && *key != BIN_DIR_ENV
        && *key != "TERM_PROGRAM"
    })
    .cloned()
    .collect();
  let push =
    |environment: &mut Vec<(std::ffi::OsString, std::ffi::OsString)>, key: &str, value: String| {
      environment.push((std::ffi::OsString::from(key), std::ffi::OsString::from(value)));
    };
  push(&mut environment, SESSION_ENV, session_id.to_string());
  push(&mut environment, WORKSPACE_ENV, workspace_id.to_string());
  push(&mut environment, TAB_ENV, tab_id.to_string());
  push(&mut environment, "TERM_PROGRAM", "zmux".to_owned());
  if let Ok(executable) = std::env::current_exe() {
    if let Some(bin_dir) = executable.parent() {
      let bin_dir = std::ffi::OsString::from(bin_dir);
      push(&mut environment, BIN_DIR_ENV, bin_dir.to_string_lossy().into_owned());
      let separator = if cfg!(windows) { ";" } else { ":" };
      // Prepend to the base PATH, falling back to the Server's own PATH
      // when the base environment does not carry one (e.g. headless).
      let base_path = environment
        .iter()
        .find(|(key, _)| key == "PATH")
        .map(|(_, value)| value.to_string_lossy().into_owned())
        .or_else(|| std::env::var_os("PATH").map(|value| value.to_string_lossy().into_owned()));
      environment.retain(|(key, _)| key != "PATH");
      let path = match base_path {
        Some(base_path) if !base_path.is_empty() => {
          format!("{}{}{}", bin_dir.to_string_lossy(), separator, base_path)
        }
        _ => bin_dir.to_string_lossy().into_owned(),
      };
      push(&mut environment, "PATH", path);
    }
  }
  environment
}

/// Maps an emulator program-status report onto the wire type. `clear`
/// removes the record; unknown states are dropped by the parser already.
fn wire_program_status(
  report: &crate::terminal_emulator::ProgramStatusReport,
) -> Option<ProgramStatus> {
  let state = match report.state.as_str() {
    "idle" => ProgramStatusState::Idle,
    "working" => ProgramStatusState::Working,
    "done" => ProgramStatusState::Done,
    "blocked" => ProgramStatusState::Blocked,
    "error" => ProgramStatusState::Error,
    _ => return None,
  };
  Some(ProgramStatus {
    state,
    app: report.app.clone(),
    kind: report.kind.clone(),
    message: report.message.clone(),
  })
}

fn sanitize_viewport(viewport: Viewport) -> Viewport {
  Viewport {
    rows: viewport.rows.max(1),
    columns: viewport.columns.max(1),
  }
}

fn next_workspace_name(session: &Session, working_directory: &std::path::Path) -> String {
  let used: HashSet<String> = session
    .workspaces()
    .iter()
    .map(|workspace| workspace.name().into_owned())
    .collect();
  let base = working_directory
    .file_name()
    .unwrap_or(working_directory.as_os_str())
    .to_string_lossy()
    .into_owned();
  if !used.contains(&base) {
    return base;
  }

  let mut number = 1_u64;
  loop {
    let candidate = format!("{base}{number}");
    if !used.contains(&candidate) {
      return candidate;
    }
    number = number.saturating_add(1);
  }
}

/// Low bits of a runtime identifier hold the per-process counter.
const RUNTIME_COUNTER_MASK: u64 = u32::MAX as u64;

/// Starts identifiers at a random per-process prefix, so they never repeat across Server
/// processes and are not guessable from a previous run.
fn runtime_id_base() -> u64 {
  let random = RandomState::new().build_hasher().finish();
  ((random >> 33) << 32) | 1
}

fn allocate_id(next: &mut u64) -> io::Result<u64> {
  let value = *next;
  if value & RUNTIME_COUNTER_MASK == RUNTIME_COUNTER_MASK {
    return Err(io::Error::other("runtime identifier space exhausted"));
  }
  *next = value + 1;
  Ok(value)
}

#[cfg(test)]
mod tests {
  use std::{
    thread,
    time::Duration,
  };

  use zmux::{
    protocol::{
      AdminRequest,
      AdminResponse,
      ClientHello,
      ClientMessage,
      ClientRequest,
      HeadlessHello,
      HeadlessRequest,
      HeadlessResult,
      ServerMessage,
      SessionSnapshot,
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
    MAX_EXITED_TABS_PER_WORKSPACE,
    run,
    tab_environment,
  };

  /// Shell for tests: the production resolution, so Windows gets
  /// pwsh/powershell/cmd and Unix gets `$SHELL`/`/bin/sh`.
  fn test_shell() -> std::path::PathBuf { crate::shell::fallback_shell() }

  fn test_environment() -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    vec![(std::ffi::OsString::from("SHELL"), test_shell().into_os_string())]
  }

  fn current_directory_session_name() -> String {
    let directory = std::env::current_dir().expect("current directory");
    directory
      .file_name()
      .unwrap_or(directory.as_os_str())
      .to_string_lossy()
      .into_owned()
  }

  fn connect_test_client(
    endpoint: &Endpoint,
    session_name: Option<String>,
    viewport: Viewport,
  ) -> (
    interprocess::local_socket::prelude::LocalSocketStream,
    SessionSnapshot,
    Vec<TerminalSnapshot>,
  ) {
    let mut client = None;
    for _ in 0..100 {
      match transport::connect(endpoint) {
        Ok(stream) => {
          client = Some(stream);
          break;
        }
        Err(_) => thread::sleep(Duration::from_millis(10)),
      }
    }
    let mut client = client.expect("connect test Client");
    write_frame(
      &mut client,
      &ClientMessage::Hello(ClientHello {
        protocol_version: zmux::protocol::PROTOCOL_VERSION,
        session_name,
        create_if_missing: false,
        fail_if_exists: false,
        shell: test_shell(),
        environment: test_environment(),
        working_directory: std::env::current_dir().expect("current directory"),
        viewport,
      }),
    )
    .expect("send hello");
    let acceptance = read_frame::<_, ServerMessage>(&mut client).expect("read acceptance");
    assert!(
      matches!(acceptance, ServerMessage::HelloAccepted { .. }),
      "expected HelloAccepted, got {acceptance:?}"
    );
    let ServerMessage::InitialState { session, terminals } =
      read_frame::<_, ServerMessage>(&mut client).expect("read initial state")
    else {
      panic!("expected initial Session state");
    };
    (client, session, terminals)
  }

  fn read_next_state(
    client: &mut interprocess::local_socket::prelude::LocalSocketStream,
  ) -> SessionSnapshot {
    loop {
      match read_frame::<_, ServerMessage>(client).expect("read server update") {
        ServerMessage::StateChanged { session, .. } => return session,
        // An error reply means the operation this wait follows failed
        // (e.g. the shell could not be spawned). Fail immediately with
        // the server's reason instead of looping forever waiting for a
        // state that will never arrive.
        ServerMessage::Reply {
          result: Err(error), ..
        } => panic!("server replied with an error: {error}"),
        ServerMessage::TerminalOutput { .. }
        | ServerMessage::TerminalChanged(_)
        | ServerMessage::Reply { .. }
        | ServerMessage::Created { .. } => {}
        message => panic!("unexpected server update: {message:?}"),
      }
    }
  }

  fn read_state_with_workspace_count(
    client: &mut interprocess::local_socket::prelude::LocalSocketStream,
    count: usize,
  ) -> SessionSnapshot {
    loop {
      let state = read_next_state(client);
      if state.workspaces.len() == count {
        return state;
      }
    }
  }

  fn read_state_with_active_workspace(
    client: &mut interprocess::local_socket::prelude::LocalSocketStream,
    workspace_id: u64,
  ) -> SessionSnapshot {
    loop {
      let state = read_next_state(client);
      if state.active_workspace_id == workspace_id {
        return state;
      }
    }
  }

  fn read_state_with_session_name(
    client: &mut interprocess::local_socket::prelude::LocalSocketStream,
    number: &str,
  ) -> SessionSnapshot {
    loop {
      let state = read_next_state(client);
      if state.number == number {
        return state;
      }
    }
  }

  fn read_state_with_workspace_directory(
    client: &mut interprocess::local_socket::prelude::LocalSocketStream,
    workspace_id: u64,
    directory: &std::path::Path,
  ) -> SessionSnapshot {
    loop {
      let state = read_next_state(client);
      if state
        .workspaces
        .iter()
        .any(|workspace| workspace.id == workspace_id && workspace.working_directory == directory)
      {
        return state;
      }
    }
  }

  fn read_state_with_active_tab_count(
    client: &mut interprocess::local_socket::prelude::LocalSocketStream,
    tab_count: usize,
  ) -> SessionSnapshot {
    loop {
      let state = read_next_state(client);
      if state
        .workspaces
        .iter()
        .find(|workspace| workspace.id == state.active_workspace_id)
        .is_some_and(|workspace| workspace.tabs.len() == tab_count)
      {
        return state;
      }
    }
  }

  #[cfg(unix)]
  fn read_until_terminal_output(
    client: &mut interprocess::local_socket::prelude::LocalSocketStream,
    tab_id: u64,
    expected: &str,
  ) {
    let mut output = Vec::new();
    loop {
      match read_frame::<_, ServerMessage>(client).expect("read terminal output") {
        ServerMessage::TerminalOutput {
          tab_id: output_tab,
          bytes,
        } if output_tab == tab_id => {
          output.extend(bytes);
          if String::from_utf8_lossy(&output).contains(expected) {
            return;
          }
        }
        ServerMessage::StateChanged { .. }
        | ServerMessage::TerminalChanged(_)
        | ServerMessage::Reply { .. }
        | ServerMessage::Created { .. }
        | ServerMessage::TerminalOutput { .. } => {}
        message => panic!("unexpected terminal message: {message:?}"),
      }
    }
  }

  fn assert_server_stopping(client: &mut interprocess::local_socket::prelude::LocalSocketStream) {
    loop {
      if matches!(
        read_frame::<_, ServerMessage>(client).expect("read stop notification"),
        ServerMessage::ServerStopping
      ) {
        break;
      }
    }
  }

  fn read_request_reply(
    client: &mut interprocess::local_socket::prelude::LocalSocketStream,
    request_id: u64,
  ) -> Result<(), String> {
    loop {
      match read_frame::<_, ServerMessage>(client).expect("read request reply") {
        ServerMessage::Reply { id, result } if id == request_id => return result,
        _ => {}
      }
    }
  }

  // Sends a `printf` command, so it needs a Unix shell.
  #[cfg(unix)]
  #[test]
  fn send_tab_text_reaches_the_tab_pty_and_maps_newline_to_enter() {
    let _spawn_guard = crate::shell::test_spawn_lock();
    let endpoint = Endpoint::try_new(Some(&format!("send-text-test-{}", std::process::id())))
      .expect("test endpoint");
    let server_endpoint = endpoint.clone();
    let server = thread::spawn(move || run(server_endpoint).expect("server loop"));
    let (mut client, state, _) = connect_test_client(&endpoint, None, Viewport {
      rows: 24,
      columns: 80,
    });
    let tab_id = state.workspaces[0].tabs[0].id;

    write_frame(&mut client, &ClientMessage::Request {
      id: 1,
      request: ClientRequest::SendTab {
        id: tab_id,
        text: "printf '__ZMUX_%s__\\n' SEND\n".to_owned(),
      },
    })
    .expect("send Tab text through the Server");
    assert_eq!(read_request_reply(&mut client, 1), Ok(()));
    read_until_terminal_output(&mut client, tab_id, "__ZMUX_SEND__");

    write_frame(&mut client, &ClientMessage::Request {
      id: 2,
      request: ClientRequest::StopServer,
    })
    .expect("stop Server");
    assert_server_stopping(&mut client);
    drop(client);
    server.join().expect("Server stops cleanly");
  }

  #[test]
  fn send_tab_text_rejects_overlong_text_and_unknown_tabs() {
    let _spawn_guard = crate::shell::test_spawn_lock();
    let endpoint = Endpoint::try_new(Some(&format!("send-limit-test-{}", std::process::id())))
      .expect("test endpoint");
    let server_endpoint = endpoint.clone();
    let server = thread::spawn(move || run(server_endpoint).expect("server loop"));
    let (mut client, state, _) = connect_test_client(&endpoint, None, Viewport {
      rows: 24,
      columns: 80,
    });
    let tab_id = state.workspaces[0].tabs[0].id;

    write_frame(&mut client, &ClientMessage::Request {
      id: 1,
      request: ClientRequest::SendTab {
        id: tab_id,
        text: "a".repeat(crate::pane::MAX_PENDING_TEXT_CHARS + 1),
      },
    })
    .expect("send overlong text");
    let overlong = read_request_reply(&mut client, 1);
    assert!(matches!(overlong, Err(ref error) if error.contains("exceeds 65536 characters")));

    write_frame(&mut client, &ClientMessage::Request {
      id: 2,
      request: ClientRequest::SendTab {
        id: u64::MAX,
        text: "a".to_owned(),
      },
    })
    .expect("send text to unknown Tab");
    let unknown = read_request_reply(&mut client, 2);
    assert!(matches!(unknown, Err(ref error) if error.contains("does not exist")));

    write_frame(&mut client, &ClientMessage::Request {
      id: 3,
      request: ClientRequest::StopServer,
    })
    .expect("stop Server");
    assert_server_stopping(&mut client);
    drop(client);
    server.join().expect("Server stops cleanly");
  }

  // Sends a `printf` command, so it needs a Unix shell.
  #[cfg(unix)]
  #[test]
  fn underscore_input_is_written_to_the_shell_pty_unchanged() {
    let _spawn_guard = crate::shell::test_spawn_lock();
    let endpoint = Endpoint::try_new(Some(&format!("underscore-pty-test-{}", std::process::id())))
      .expect("test endpoint");
    let server_endpoint = endpoint.clone();
    let server = thread::spawn(move || run(server_endpoint).expect("server loop"));
    let (mut client, state, _) = connect_test_client(&endpoint, None, Viewport {
      rows: 24,
      columns: 80,
    });
    let tab_id = state.workspaces[0].tabs[0].id;

    write_frame(&mut client, &ClientMessage::Request {
      id: 1,
      request: ClientRequest::Input(b"printf '__ZMUX_UNDERSCORE_42__\\n'\r".to_vec()),
    })
    .expect("send underscore input through the Server to the PTY");
    read_until_terminal_output(&mut client, tab_id, "__ZMUX_UNDERSCORE_42__");

    write_frame(&mut client, &ClientMessage::Request {
      id: 2,
      request: ClientRequest::StopServer,
    })
    .expect("stop Server");
    assert_server_stopping(&mut client);
    drop(client);
    server.join().expect("Server stops cleanly");
  }

  #[test]
  fn tab_selection_broadcasts_state_without_terminal_snapshots() {
    let _spawn_guard = crate::shell::test_spawn_lock();
    let endpoint = Endpoint::try_new(Some(&format!("selection-state-test-{}", std::process::id())))
      .expect("test endpoint");
    let server_endpoint = endpoint.clone();
    let server = thread::spawn(move || run(server_endpoint).expect("server loop"));
    let (mut client, _, _) = connect_test_client(&endpoint, None, Viewport {
      rows: 24,
      columns: 80,
    });

    write_frame(&mut client, &ClientMessage::Request {
      id: 1,
      request: ClientRequest::NewTab {
        workspace_id: None,
        name: None,
        command: None,
        focus: true,
      },
    })
    .expect("create second Tab");
    let state = read_state_with_active_tab_count(&mut client, 2);
    let first_tab = state.workspaces[0].tabs[0].id;

    write_frame(&mut client, &ClientMessage::Request {
      id: 2,
      request: ClientRequest::SelectTab(1),
    })
    .expect("select first Tab");
    let terminals = loop {
      match read_frame::<_, ServerMessage>(&mut client).expect("read Tab selection update") {
        ServerMessage::StateChanged { session, terminals } => {
          assert_eq!(session.workspaces[0].active_tab_id, first_tab);
          break terminals;
        }
        ServerMessage::TerminalOutput { .. }
        | ServerMessage::TerminalChanged(_)
        | ServerMessage::Reply { .. }
        | ServerMessage::Created { .. } => {}
        message => panic!("unexpected Tab selection update: {message:?}"),
      }
    };
    assert!(terminals.is_empty(), "tab selection must not resend terminal contents");

    write_frame(&mut client, &ClientMessage::Request {
      id: 3,
      request: ClientRequest::StopServer,
    })
    .expect("stop Server");
    assert_server_stopping(&mut client);
    drop(client);
    server.join().expect("Server stops cleanly");
  }

  #[test]
  fn tab_move_swaps_indices_and_rejects_invalid_targets() {
    let _spawn_guard = crate::shell::test_spawn_lock();
    let endpoint = Endpoint::try_new(Some(&format!("move-tab-test-{}", std::process::id())))
      .expect("test endpoint");
    let server_endpoint = endpoint.clone();
    let server = thread::spawn(move || run(server_endpoint).expect("server loop"));
    let (mut client, _, _) = connect_test_client(&endpoint, None, Viewport {
      rows: 24,
      columns: 80,
    });

    write_frame(&mut client, &ClientMessage::Request {
      id: 1,
      request: ClientRequest::NewTab {
        workspace_id: None,
        name: None,
        command: None,
        focus: true,
      },
    })
    .expect("create second Tab");
    let state = read_state_with_active_tab_count(&mut client, 2);
    let first_tab = state.workspaces[0].tabs[0].id;
    let second_tab = state.workspaces[0].tabs[1].id;

    for (id, index) in [(2_u64, 0_i64), (3, 3)] {
      write_frame(&mut client, &ClientMessage::Request {
        id,
        request: ClientRequest::MoveTab {
          id: second_tab,
          index,
        },
      })
      .expect("send invalid Tab move");
      loop {
        match read_frame::<_, ServerMessage>(&mut client).expect("read invalid Tab move reply") {
          ServerMessage::Reply {
            id: reply_id,
            result,
          } if reply_id == id => {
            assert!(result.is_err(), "index {index} must be rejected");
            break;
          }
          ServerMessage::Reply { .. }
          | ServerMessage::Created { .. }
          | ServerMessage::TerminalOutput { .. }
          | ServerMessage::TerminalChanged(_)
          | ServerMessage::StateChanged { .. } => {}
          message => panic!("unexpected reply to invalid Tab move: {message:?}"),
        }
      }
    }

    write_frame(&mut client, &ClientMessage::Request {
      id: 4,
      request: ClientRequest::MoveTab {
        id: second_tab,
        index: 1,
      },
    })
    .expect("move second Tab to first index");
    loop {
      match read_frame::<_, ServerMessage>(&mut client).expect("read Tab move state") {
        ServerMessage::StateChanged { session, .. } => {
          let tabs = &session.workspaces[0].tabs;
          assert_eq!((tabs[0].id, tabs[0].index), (second_tab, 1));
          assert_eq!((tabs[1].id, tabs[1].index), (first_tab, 2));
          break;
        }
        ServerMessage::TerminalOutput { .. }
        | ServerMessage::TerminalChanged(_)
        | ServerMessage::Reply { .. }
        | ServerMessage::Created { .. } => {}
        message => panic!("unexpected Tab move update: {message:?}"),
      }
    }

    write_frame(&mut client, &ClientMessage::Request {
      id: 5,
      request: ClientRequest::StopServer,
    })
    .expect("stop Server");
    assert_server_stopping(&mut client);
    drop(client);
    server.join().expect("Server stops cleanly");
  }

  #[test]
  fn tab_rename_updates_the_name_and_allows_duplicate_names() {
    let _spawn_guard = crate::shell::test_spawn_lock();
    let endpoint = Endpoint::try_new(Some(&format!("rename-tab-test-{}", std::process::id())))
      .expect("test endpoint");
    let server_endpoint = endpoint.clone();
    let server = thread::spawn(move || run(server_endpoint).expect("server loop"));
    let (mut client, _, _) = connect_test_client(&endpoint, None, Viewport {
      rows: 24,
      columns: 80,
    });

    write_frame(&mut client, &ClientMessage::Request {
      id: 1,
      request: ClientRequest::NewTab {
        workspace_id: None,
        name: None,
        command: None,
        focus: true,
      },
    })
    .expect("create second Tab");
    let state = read_state_with_active_tab_count(&mut client, 2);
    let first_tab = state.workspaces[0].tabs[0].id;
    let second_tab = state.workspaces[0].tabs[1].id;
    let taken = "taken".to_owned();

    write_frame(&mut client, &ClientMessage::Request {
      id: 2,
      request: ClientRequest::RenameTab {
        id: second_tab,
        name: Some(taken.clone()),
      },
    })
    .expect("rename to a duplicate name");
    loop {
      match read_frame::<_, ServerMessage>(&mut client).expect("read duplicate rename reply") {
        ServerMessage::Reply { id: 2, result } => {
          assert!(result.is_ok(), "duplicate Tab names are allowed");
          break;
        }
        ServerMessage::Reply { .. }
        | ServerMessage::Created { .. }
        | ServerMessage::TerminalOutput { .. }
        | ServerMessage::TerminalChanged(_)
        | ServerMessage::StateChanged { .. } => {}
        message => panic!("unexpected reply to duplicate rename: {message:?}"),
      }
    }

    write_frame(&mut client, &ClientMessage::Request {
      id: 3,
      request: ClientRequest::RenameTab {
        id: first_tab,
        name: Some("renamed".to_owned()),
      },
    })
    .expect("rename first Tab");
    loop {
      match read_frame::<_, ServerMessage>(&mut client).expect("read Tab rename state") {
        ServerMessage::StateChanged { session, .. } => {
          assert_eq!(session.workspaces[0].tabs[0].name, "renamed");
          break;
        }
        ServerMessage::TerminalOutput { .. }
        | ServerMessage::TerminalChanged(_)
        | ServerMessage::Reply { .. }
        | ServerMessage::Created { .. } => {}
        message => panic!("unexpected Tab rename update: {message:?}"),
      }
    }

    write_frame(&mut client, &ClientMessage::Request {
      id: 4,
      request: ClientRequest::StopServer,
    })
    .expect("stop Server");
    assert_server_stopping(&mut client);
    drop(client);
    server.join().expect("Server stops cleanly");
  }

  #[test]
  fn creating_a_session_switches_only_the_requesting_client() {
    let _spawn_guard = crate::shell::test_spawn_lock();
    let endpoint = Endpoint::try_new(Some(&format!("create-session-test-{}", std::process::id())))
      .expect("test endpoint");
    let server_endpoint = endpoint.clone();
    let server = thread::spawn(move || run(server_endpoint).expect("server loop"));
    let initial_name = current_directory_session_name();
    let (mut first, _, _) = connect_test_client(&endpoint, None, Viewport {
      rows: 24,
      columns: 80,
    });
    let (mut second, _, _) = connect_test_client(&endpoint, Some(initial_name.clone()), Viewport {
      rows: 24,
      columns: 80,
    });
    let working_directory = std::env::current_dir().expect("current directory");

    write_frame(&mut first, &ClientMessage::Request {
      id: 1,
      request: ClientRequest::CreateSession {
        name: Some("review".to_owned()),
        working_directory: working_directory.clone(),
        workspace_name: Some("main".to_owned()),
      },
    })
    .expect("create and switch Session");
    let created = read_state_with_session_name(&mut first, "review");
    assert_eq!(created.workspaces[0].name, "main");
    assert_eq!(created.workspaces[0].working_directory, working_directory);
    assert_eq!(read_state_with_session_name(&mut second, &initial_name).number, initial_name);

    write_frame(&mut first, &ClientMessage::Request {
      id: 2,
      request: ClientRequest::CreateSession {
        name: Some("review".to_owned()),
        working_directory: std::env::current_dir().expect("current directory"),
        workspace_name: None,
      },
    })
    .expect("attempt duplicate Session creation");
    loop {
      match read_frame::<_, ServerMessage>(&mut first).expect("read duplicate creation reply") {
        ServerMessage::Reply {
          id: 2,
          result: Err(error),
        } => {
          assert!(error.contains("already exists"));
          break;
        }
        ServerMessage::Reply { .. }
        | ServerMessage::Created { .. }
        | ServerMessage::StateChanged { .. }
        | ServerMessage::TerminalOutput { .. }
        | ServerMessage::TerminalChanged(_) => {}
        message => panic!("unexpected duplicate creation response: {message:?}"),
      }
    }

    write_frame(&mut first, &ClientMessage::Request {
      id: 3,
      request: ClientRequest::StopServer,
    })
    .expect("stop Server");
    assert_server_stopping(&mut first);
    assert_server_stopping(&mut second);
    drop(first);
    drop(second);
    server.join().expect("Server stops cleanly");
  }

  // Developer approved: do not remove.
  #[test]
  fn attached_clients_share_workspace_changes_and_closing_cascades() {
    let _spawn_guard = crate::shell::test_spawn_lock();
    let endpoint = Endpoint::try_new(Some(&format!("multi-client-test-{}", std::process::id())))
      .expect("test endpoint");
    let server_endpoint = endpoint.clone();
    let server = thread::spawn(move || run(server_endpoint).expect("server loop"));
    let initial_name = current_directory_session_name();
    let (mut first, first_state, first_terminals) =
      connect_test_client(&endpoint, None, Viewport {
        rows: 24,
        columns: 80,
      });
    assert_eq!(first_state.number, initial_name);
    let (mut second, second_state, second_terminals) =
      connect_test_client(&endpoint, Some(initial_name.clone()), Viewport {
        rows: 40,
        columns: 120,
      });
    assert_eq!(second_state.number, initial_name);
    assert_eq!((first_terminals[0].rows, first_terminals[0].columns), (24, 80));
    assert_eq!((second_terminals[0].rows, second_terminals[0].columns), (40, 120));
    let (mut third, third_state, _) = connect_test_client(&endpoint, None, Viewport {
      rows: 24,
      columns: 80,
    });
    let second_name = format!("{initial_name}1");
    assert_eq!(
      third_state.number, second_name,
      "a no-target launch derives a unique Session name from its directory"
    );

    write_frame(&mut first, &ClientMessage::Request {
      id: 2,
      request: ClientRequest::CreateWorkspace {
        session_id: None,
        working_directory: std::env::current_dir().expect("current directory"),
        name: Some("shared".to_owned()),
        focus: true,
      },
    })
    .expect("create Workspace");
    let first_update = read_state_with_workspace_count(&mut first, 2);
    let second_update = read_state_with_workspace_count(&mut second, 2);
    assert_eq!(first_update, second_update);
    assert_eq!(first_update.workspaces.len(), 2);
    assert_eq!(first_update.workspaces[first_update.workspaces.len() - 1].name, "shared");
    assert_eq!(
      first_update.active_workspace_id,
      first_update.workspaces.last().expect("new Workspace").id
    );

    let original_workspace_id = first_state.workspaces[0].id;
    let active_workspace_id = first_update.active_workspace_id;
    write_frame(&mut second, &ClientMessage::Request {
      id: 3,
      request: ClientRequest::SelectWorkspace(original_workspace_id),
    })
    .expect("switch shared Workspace");
    let first_selection = read_state_with_active_workspace(&mut first, original_workspace_id);
    let second_selection = read_state_with_active_workspace(&mut second, original_workspace_id);
    assert_eq!(first_selection, second_selection);
    assert_eq!(first_selection.active_workspace_id, original_workspace_id);

    write_frame(&mut first, &ClientMessage::Request {
      id: 4,
      request: ClientRequest::SelectWorkspace(active_workspace_id),
    })
    .expect("switch back to the new Workspace");
    let _ = read_state_with_active_workspace(&mut first, active_workspace_id);
    let _ = read_state_with_active_workspace(&mut second, active_workspace_id);

    let active_tab = first_update
      .workspaces
      .last()
      .and_then(|workspace| workspace.tabs.first())
      .expect("new Workspace starts with a Tab")
      .id;
    write_frame(&mut second, &ClientMessage::Request {
      id: 5,
      request: ClientRequest::CloseTab { id: None },
    })
    .expect("close active Tab");
    let after_close_first = read_state_with_workspace_count(&mut first, 1);
    let after_close_second = read_state_with_workspace_count(&mut second, 1);
    assert_eq!(after_close_first, after_close_second);
    assert_eq!(after_close_first.workspaces.len(), 1);
    assert_ne!(after_close_first.active_workspace_id, first_update.active_workspace_id);
    assert!(
      !after_close_first
        .workspaces
        .iter()
        .flat_map(|workspace| &workspace.tabs)
        .any(|tab| tab.id == active_tab)
    );

    write_frame(&mut first, &ClientMessage::Request {
      id: 6,
      request: ClientRequest::KillSession { id: None },
    })
    .expect("kill Session");
    assert_eq!(read_state_with_session_name(&mut first, &second_name).number, second_name);
    assert_eq!(read_state_with_session_name(&mut second, &second_name).number, second_name);

    write_frame(&mut first, &ClientMessage::Request {
      id: 7,
      request: ClientRequest::StopServer,
    })
    .expect("stop Server");
    assert_server_stopping(&mut first);
    assert_server_stopping(&mut second);
    assert_server_stopping(&mut third);
    drop(first);
    drop(second);
    drop(third);
    server.join().expect("Server stops cleanly");
  }

  #[cfg(unix)]
  // Developer approved: do not remove.
  #[test]
  fn workspace_directory_changes_only_affect_new_tabs() {
    let _spawn_guard = crate::shell::test_spawn_lock();
    let root = std::env::temp_dir().join(format!("zmux-cwd-test-{}", std::process::id()));
    let first_directory = root.join("first");
    let second_directory = root.join("second");
    std::fs::create_dir_all(&first_directory).expect("create first test directory");
    std::fs::create_dir_all(&second_directory).expect("create second test directory");

    let endpoint =
      Endpoint::try_new(Some(&format!("cwd-test-{}", std::process::id()))).expect("test endpoint");
    let server_endpoint = endpoint.clone();
    let server = thread::spawn(move || run(server_endpoint).expect("server loop"));
    let (mut client, _, _) = connect_test_client(&endpoint, None, Viewport {
      rows: 24,
      columns: 80,
    });

    write_frame(&mut client, &ClientMessage::Request {
      id: 1,
      request: ClientRequest::CreateWorkspace {
        session_id: None,
        working_directory: first_directory.clone(),
        name: None,
        focus: true,
      },
    })
    .expect("create Workspace");
    let state = read_state_with_workspace_count(&mut client, 2);
    let workspace_id = state.active_workspace_id;
    let original_tab_id = state
      .workspaces
      .iter()
      .find(|workspace| workspace.id == workspace_id)
      .and_then(|workspace| workspace.tabs.first())
      .expect("new Workspace has a Tab")
      .id;
    assert_eq!(
      state
        .workspaces
        .iter()
        .find(|workspace| workspace.id == workspace_id)
        .expect("new active Workspace")
        .name,
      "first"
    );
    write_frame(&mut client, &ClientMessage::Request {
      id: 2,
      request: ClientRequest::Input(b"pwd\r".to_vec()),
    })
    .expect("run pwd in first Tab");
    read_until_terminal_output(&mut client, original_tab_id, &first_directory.to_string_lossy());

    write_frame(&mut client, &ClientMessage::Request {
      id: 3,
      request: ClientRequest::EditWorkspace {
        id: Some(workspace_id),
        working_directory: second_directory.clone(),
        name: None,
      },
    })
    .expect("edit Workspace directory");
    let edited_state =
      read_state_with_workspace_directory(&mut client, workspace_id, &second_directory);
    assert_eq!(
      edited_state
        .workspaces
        .iter()
        .find(|workspace| workspace.id == workspace_id)
        .expect("edited Workspace")
        .name,
      "first"
    );
    write_frame(&mut client, &ClientMessage::Request {
      id: 4,
      request: ClientRequest::NewTab {
        workspace_id: None,
        name: None,
        command: None,
        focus: true,
      },
    })
    .expect("create Tab after directory edit");
    let state = read_state_with_active_tab_count(&mut client, 2);
    let new_tab_id = state
      .workspaces
      .iter()
      .find(|workspace| workspace.id == workspace_id)
      .and_then(|workspace| {
        workspace
          .tabs
          .iter()
          .find(|tab| tab.id == workspace.active_tab_id)
      })
      .expect("new active Tab")
      .id;
    assert_ne!(new_tab_id, original_tab_id);
    write_frame(&mut client, &ClientMessage::Request {
      id: 5,
      request: ClientRequest::Input(b"pwd\r".to_vec()),
    })
    .expect("run pwd in new Tab");
    read_until_terminal_output(&mut client, new_tab_id, &second_directory.to_string_lossy());

    write_frame(&mut client, &ClientMessage::Request {
      id: 6,
      request: ClientRequest::CreateWorkspace {
        session_id: None,
        working_directory: first_directory.clone(),
        name: None,
        focus: true,
      },
    })
    .expect("create duplicate Workspace");
    let duplicate_state = read_state_with_workspace_count(&mut client, 3);
    assert_eq!(
      duplicate_state
        .workspaces
        .iter()
        .find(|workspace| workspace.id == duplicate_state.active_workspace_id)
        .expect("new duplicate Workspace")
        .name,
      "first1"
    );

    write_frame(&mut client, &ClientMessage::Request {
      id: 7,
      request: ClientRequest::CreateWorkspace {
        session_id: None,
        working_directory: first_directory,
        name: None,
        focus: true,
      },
    })
    .expect("create second duplicate Workspace");
    let second_duplicate_state = read_state_with_workspace_count(&mut client, 4);
    assert_eq!(
      second_duplicate_state
        .workspaces
        .iter()
        .find(|workspace| workspace.id == second_duplicate_state.active_workspace_id)
        .expect("new second duplicate Workspace")
        .name,
      "first2"
    );

    write_frame(&mut client, &ClientMessage::Request {
      id: 8,
      request: ClientRequest::StopServer,
    })
    .expect("stop Server");
    assert_server_stopping(&mut client);
    drop(client);
    server.join().expect("Server stops cleanly");
    std::fs::remove_dir_all(root).expect("remove test directories");
  }

  #[test]
  fn admin_prepares_a_session_before_client_attachment() {
    let _spawn_guard = crate::shell::test_spawn_lock();
    let endpoint = Endpoint::try_new(Some(&format!("prepare-session-test-{}", std::process::id())))
      .expect("test endpoint");
    let server_endpoint = endpoint.clone();
    let server = thread::spawn(move || run(server_endpoint).expect("server loop"));
    let mut admin = connect_for_hello(&endpoint);
    let request = || AdminRequest::PrepareSession {
      session_name: Some("prepared".to_owned()),
      create_if_missing: true,
      fail_if_exists: false,
      working_directory: std::env::current_dir().expect("current directory"),
      shell: test_shell(),
      environment: test_environment(),
      viewport: Viewport {
        rows: 24,
        columns: 80,
      },
    };
    write_frame(&mut admin, &ClientMessage::Admin(request())).expect("prepare Session");
    assert!(matches!(
      read_frame::<_, ServerMessage>(&mut admin).expect("read prepared Session response"),
      ServerMessage::AdminResult {
        result: Ok(AdminResponse::SessionReady { ref name, created: true }),
      } if name == "prepared"
    ));
    drop(admin);

    let mut attach = connect_for_hello(&endpoint);
    write_frame(
      &mut attach,
      &ClientMessage::Hello(ClientHello {
        protocol_version: zmux::protocol::PROTOCOL_VERSION,
        session_name: Some("prepared".to_owned()),
        create_if_missing: false,
        fail_if_exists: false,
        shell: test_shell(),
        environment: test_environment(),
        working_directory: std::env::current_dir().expect("current directory"),
        viewport: Viewport {
          rows: 24,
          columns: 80,
        },
      }),
    )
    .expect("attach prepared Session");
    let mut accepted = false;
    let mut initial_state = false;
    while !initial_state {
      match read_frame::<_, ServerMessage>(&mut attach).expect("read attach handshake") {
        ServerMessage::HelloAccepted { .. } => accepted = true,
        ServerMessage::InitialState { session, .. } => {
          assert!(accepted, "server accepts Client before sending initial state");
          assert_eq!(session.number, "prepared");
          initial_state = true;
        }
        other => panic!("unexpected attach message: {other:?}"),
      }
    }
    drop(attach);

    let mut admin = connect_for_hello(&endpoint);
    write_frame(
      &mut admin,
      &ClientMessage::Admin(AdminRequest::PrepareSession {
        session_name: Some("prepared".to_owned()),
        create_if_missing: true,
        fail_if_exists: true,
        working_directory: std::env::current_dir().expect("current directory"),
        shell: test_shell(),
        environment: test_environment(),
        viewport: Viewport {
          rows: 24,
          columns: 80,
        },
      }),
    )
    .expect("request strict duplicate");
    assert!(matches!(
      read_frame::<_, ServerMessage>(&mut admin).expect("read strict duplicate response"),
      ServerMessage::AdminResult { result: Err(reason) } if reason.contains("already exists")
    ));
    drop(admin);

    let mut admin = connect_for_hello(&endpoint);
    write_frame(&mut admin, &ClientMessage::Admin(AdminRequest::StopServer))
      .expect("stop prepared Session Server");
    let _ = read_frame::<_, ServerMessage>(&mut admin).expect("read stop response");
    drop(admin);
    server.join().expect("Server stops cleanly");
  }

  // Developer approved: do not remove.
  #[test]
  fn attach_to_unknown_session_name_is_rejected() {
    let _spawn_guard = crate::shell::test_spawn_lock();
    let endpoint = Endpoint::try_new(Some(&format!("unknown-session-test-{}", std::process::id())))
      .expect("test endpoint");
    let server_endpoint = endpoint.clone();
    let server = thread::spawn(move || run(server_endpoint).expect("server loop"));
    let mut client = connect_for_hello(&endpoint);
    write_frame(
      &mut client,
      &ClientMessage::Hello(ClientHello {
        protocol_version: zmux::protocol::PROTOCOL_VERSION,
        session_name: Some("42".to_owned()),
        create_if_missing: false,
        fail_if_exists: false,
        shell: test_shell(),
        environment: test_environment(),
        working_directory: std::env::current_dir().expect("current directory"),
        viewport: Viewport {
          rows: 24,
          columns: 80,
        },
      }),
    )
    .expect("request missing Session");

    let ServerMessage::HelloRejected { reason } =
      read_frame::<_, ServerMessage>(&mut client).expect("read attach error")
    else {
      panic!("missing Session should be rejected");
    };
    assert!(reason.contains("42"));
    drop(client);
    server.join().expect("Server exits without Sessions");
  }

  // Developer approved: do not remove.
  #[test]
  fn incompatible_client_protocol_is_rejected_without_a_session() {
    let _spawn_guard = crate::shell::test_spawn_lock();
    let endpoint = Endpoint::try_new(Some(&format!("version-test-{}", std::process::id())))
      .expect("test endpoint");
    let server_endpoint = endpoint.clone();
    let server = thread::spawn(move || run(server_endpoint).expect("server loop"));
    let mut client = connect_for_hello(&endpoint);
    write_frame(
      &mut client,
      &ClientMessage::Hello(ClientHello {
        protocol_version: zmux::protocol::PROTOCOL_VERSION + 1,
        session_name: None,
        create_if_missing: false,
        fail_if_exists: false,
        shell: test_shell(),
        environment: test_environment(),
        working_directory: std::env::current_dir().expect("current directory"),
        viewport: Viewport {
          rows: 24,
          columns: 80,
        },
      }),
    )
    .expect("send incompatible protocol version");
    assert!(matches!(
      read_frame::<_, ServerMessage>(&mut client).expect("read protocol rejection"),
      ServerMessage::HelloRejected { .. }
    ));
    drop(client);
    server.join().expect("Server exits without Sessions");
  }

  fn connect_for_hello(
    endpoint: &Endpoint,
  ) -> interprocess::local_socket::prelude::LocalSocketStream {
    for _ in 0..100 {
      match transport::connect(endpoint) {
        Ok(stream) => return stream,
        Err(_) => thread::sleep(Duration::from_millis(10)),
      }
    }
    panic!("Server listener becomes ready")
  }

  // Developer approved: do not remove.
  #[test]
  fn closing_the_final_tab_cascades_to_session_and_server_shutdown() {
    let _spawn_guard = crate::shell::test_spawn_lock();
    let endpoint = Endpoint::try_new(Some(&format!("cascade-test-{}", std::process::id())))
      .expect("test endpoint");
    let server_endpoint = endpoint.clone();
    let server = thread::spawn(move || run(server_endpoint).expect("server loop"));
    let (mut client, _, _) = connect_test_client(&endpoint, None, Viewport {
      rows: 24,
      columns: 80,
    });

    write_frame(&mut client, &ClientMessage::Request {
      id: 1,
      request: ClientRequest::CloseTab { id: None },
    })
    .expect("close final Tab");
    // The shell can emit terminal output racing the closure, so skip
    // output frames until the SessionClosed arrives.
    loop {
      match read_frame::<_, ServerMessage>(&mut client).expect("read Session closure") {
        ServerMessage::SessionClosed => break,
        ServerMessage::TerminalOutput { .. }
        | ServerMessage::TerminalChanged(_)
        | ServerMessage::StateChanged { .. }
        | ServerMessage::Reply { .. }
        | ServerMessage::Created { .. } => {}
        message => panic!("unexpected server update: {message:?}"),
      }
    }
    drop(client);
    server
      .join()
      .expect("Server exits after final Session closes");
  }

  // Developer approved: do not remove.
  #[test]
  fn shell_exit_closes_the_tab_and_final_session() {
    let _spawn_guard = crate::shell::test_spawn_lock();
    let endpoint = Endpoint::try_new(Some(&format!("shell-exit-test-{}", std::process::id())))
      .expect("test endpoint");
    let server_endpoint = endpoint.clone();
    let server = thread::spawn(move || run(server_endpoint).expect("server loop"));
    let (mut client, initial_state, _) = connect_test_client(&endpoint, None, Viewport {
      rows: 24,
      columns: 80,
    });
    let initial_tab_id = initial_state.workspaces[0].tabs[0].id;

    write_frame(&mut client, &ClientMessage::Request {
      id: 1,
      request: ClientRequest::NewTab {
        workspace_id: None,
        name: None,
        command: None,
        focus: true,
      },
    })
    .expect("create second Tab");
    let state = read_state_with_active_tab_count(&mut client, 2);
    let exited_tab_id = state
      .workspaces
      .iter()
      .find(|workspace| workspace.id == state.active_workspace_id)
      .expect("active Workspace")
      .active_tab_id;

    write_frame(&mut client, &ClientMessage::Request {
      id: 2,
      request: ClientRequest::Input(b"exit\r".to_vec()),
    })
    .expect("exit shell");
    let state = read_state_with_active_tab_count(&mut client, 1);
    let workspace = state
      .workspaces
      .iter()
      .find(|workspace| workspace.id == state.active_workspace_id)
      .expect("active Workspace");
    assert_eq!(workspace.tabs[0].id, initial_tab_id);
    assert_ne!(workspace.tabs[0].id, exited_tab_id);

    write_frame(&mut client, &ClientMessage::Request {
      id: 3,
      request: ClientRequest::CloseTab { id: None },
    })
    .expect("close remaining Tab");
    loop {
      match read_frame::<_, ServerMessage>(&mut client).expect("read final Session closure") {
        ServerMessage::SessionClosed => break,
        ServerMessage::TerminalOutput { .. }
        | ServerMessage::TerminalChanged(_)
        | ServerMessage::StateChanged { .. }
        | ServerMessage::Reply { .. }
        | ServerMessage::Created { .. } => {}
        message => panic!("unexpected server update: {message:?}"),
      }
    }
    drop(client);
    server.join().expect("Server exits after final Tab closes");
  }

  #[test]
  fn unnamed_session_uses_working_directory_name() {
    let _spawn_guard = crate::shell::test_spawn_lock();
    let endpoint = Endpoint::try_new(Some(&format!("server-dir-name-test-{}", std::process::id())))
      .expect("test endpoint");
    let server_endpoint = endpoint.clone();
    let server = thread::spawn(move || run(server_endpoint).expect("server loop"));
    let directory =
      std::env::temp_dir().join(format!("zmux-session-name-test-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("create Session directory");
    let expected = directory
      .file_name()
      .expect("directory name")
      .to_string_lossy()
      .into_owned();

    let mut client = None;
    for _ in 0..100 {
      match transport::connect(&endpoint) {
        Ok(stream) => {
          client = Some(stream);
          break;
        }
        Err(_) => thread::sleep(Duration::from_millis(10)),
      }
    }
    let mut client = client.expect("server listener becomes ready");
    write_frame(
      &mut client,
      &ClientMessage::Hello(ClientHello {
        protocol_version: zmux::protocol::PROTOCOL_VERSION,
        session_name: None,
        create_if_missing: false,
        fail_if_exists: false,
        shell: test_shell(),
        environment: test_environment(),
        working_directory: directory.clone(),
        viewport: Viewport {
          rows: 24,
          columns: 80,
        },
      }),
    )
    .expect("send Client hello");
    let acceptance = read_frame::<_, ServerMessage>(&mut client).expect("read acceptance");
    assert!(
      matches!(&acceptance, ServerMessage::HelloAccepted { session_name, .. } if session_name == &expected),
      "expected HelloAccepted for {expected}, got {acceptance:?}"
    );

    write_frame(&mut client, &ClientMessage::Request {
      id: 1,
      request: ClientRequest::StopServer,
    })
    .expect("stop Server");
    assert_server_stopping(&mut client);
    drop(client);
    server.join().expect("Server stops cleanly");
    std::fs::remove_dir_all(&directory).expect("remove Session directory");
  }

  // Developer approved: do not remove.
  #[test]
  fn no_target_connection_uses_directory_name_and_stop_destroys_server() {
    let _spawn_guard = crate::shell::test_spawn_lock();
    let endpoint = Endpoint::try_new(Some(&format!("server-test-{}", std::process::id())))
      .expect("test endpoint");
    let server_endpoint = endpoint.clone();
    let server = thread::spawn(move || run(server_endpoint).expect("server loop"));

    let mut client = None;
    for _ in 0..100 {
      match transport::connect(&endpoint) {
        Ok(stream) => {
          client = Some(stream);
          break;
        }
        Err(_) => thread::sleep(Duration::from_millis(10)),
      }
    }
    let mut client = client.expect("server listener becomes ready");
    let working_directory = std::env::current_dir().expect("current directory");
    let session_name = current_directory_session_name();
    write_frame(
      &mut client,
      &ClientMessage::Hello(ClientHello {
        protocol_version: zmux::protocol::PROTOCOL_VERSION,
        session_name: None,
        create_if_missing: false,
        fail_if_exists: false,
        shell: test_shell(),
        environment: test_environment(),
        working_directory: working_directory.clone(),
        viewport: Viewport {
          rows: 24,
          columns: 80,
        },
      }),
    )
    .expect("send Client hello");

    assert!(matches!(
      read_frame::<_, ServerMessage>(&mut client).expect("read acceptance"),
      ServerMessage::HelloAccepted { session_name: accepted, .. } if accepted == session_name
    ));
    let ServerMessage::InitialState { session, .. } =
      read_frame::<_, ServerMessage>(&mut client).expect("read initial state")
    else {
      panic!("Server should send initial state after accepting Client");
    };
    assert_eq!(session.number, session_name);
    assert_eq!(session.workspaces.len(), 1);
    assert_eq!(session.workspaces[0].working_directory, working_directory);
    assert_eq!(session.workspaces[0].tabs.len(), 1);

    write_frame(&mut client, &ClientMessage::Request {
      id: 1,
      request: ClientRequest::Detach,
    })
    .expect("detach Client");
    // Shell terminal output can race these control frames, so skip
    // output frames while waiting for each one.
    loop {
      match read_frame::<_, ServerMessage>(&mut client).expect("read detach reply") {
        ServerMessage::Reply { result: Ok(()), .. } => break,
        ServerMessage::TerminalOutput { .. }
        | ServerMessage::TerminalChanged(_)
        | ServerMessage::StateChanged { .. }
        | ServerMessage::Created { .. } => {}
        message => panic!("unexpected server update: {message:?}"),
      }
    }
    loop {
      match read_frame::<_, ServerMessage>(&mut client).expect("read detach event") {
        ServerMessage::Detached => break,
        ServerMessage::TerminalOutput { .. }
        | ServerMessage::TerminalChanged(_)
        | ServerMessage::StateChanged { .. }
        | ServerMessage::Reply { .. }
        | ServerMessage::Created { .. } => {}
        message => panic!("unexpected server update: {message:?}"),
      }
    }
    drop(client);

    let (mut reattached, reattached_state, _) =
      connect_test_client(&endpoint, Some(session_name.clone()), Viewport {
        rows: 24,
        columns: 80,
      });
    assert_eq!(reattached_state.number, session_name);
    assert_eq!(reattached_state.workspaces.len(), 1);

    write_frame(&mut reattached, &ClientMessage::Request {
      id: 2,
      request: ClientRequest::StopServer,
    })
    .expect("request Server shutdown");
    assert_server_stopping(&mut reattached);
    drop(reattached);
    server.join().expect("Server terminates after stop-server");
  }

  // Developer approved: do not remove.
  #[test]
  fn headless_requests_create_list_rename_and_stop_without_client_attachment() {
    let _spawn_guard = crate::shell::test_spawn_lock();
    let endpoint = Endpoint::try_new(Some(&format!("headless-test-{}", std::process::id())))
      .expect("test endpoint");
    let server_endpoint = endpoint.clone();
    let server = thread::spawn(move || run(server_endpoint).expect("server loop"));
    let mut client = connect_for_hello(&endpoint);
    let directory = std::env::current_dir().expect("current directory");
    write_frame(
      &mut client,
      &ClientMessage::HeadlessHello(HeadlessHello {
        protocol_version: zmux::protocol::PROTOCOL_VERSION,
        working_directory: directory.clone(),
        shell: test_shell(),
        environment: test_environment(),
      }),
    )
    .expect("send headless hello");

    let request =
      |client: &mut interprocess::local_socket::prelude::LocalSocketStream, id, request| {
        write_frame(client, &ClientMessage::HeadlessRequest { id, request })
          .expect("send headless request");
        match read_frame::<_, ServerMessage>(client).expect("read headless reply") {
          ServerMessage::HeadlessReply {
            id: reply_id,
            result,
          } if reply_id == id => result,
          message => panic!("unexpected headless response: {message:?}"),
        }
      };

    let Ok(HeadlessResult::Created(session_id)) =
      request(&mut client, 1, HeadlessRequest::SessionCreate {
        name: Some("headless".to_owned()),
        workspace_name: Some("project".to_owned()),
      })
    else {
      panic!("session create should return the new Session id");
    };
    assert!(matches!(
      request(&mut client, 2, HeadlessRequest::WorkspaceCreate {
        session_id: Some(session_id.clone()),
        name: None,
        working_directory: directory,
        focus: true,
      }),
      Ok(HeadlessResult::Created(_))
    ));
    assert!(
      request(&mut client, 3, HeadlessRequest::SessionCreate {
        name: Some("bad:name".to_owned()),
        workspace_name: None,
      })
      .is_err()
    );
    let workspaces = request(&mut client, 4, HeadlessRequest::WorkspaceList {
      session_id: Some(session_id.clone()),
    })
    .expect("list Workspaces");
    let HeadlessResult::Workspaces(workspaces) = workspaces else {
      panic!("workspace list should return workspace data");
    };
    assert_eq!(workspaces.len(), 2);
    assert_eq!(workspaces[0].name, "project");
    let project_workspace = workspaces[0].id.clone();

    let Ok(HeadlessResult::Created(extra_tab)) =
      request(&mut client, 5, HeadlessRequest::TabCreate {
        workspace_id: Some(project_workspace.clone()),
        name: Some("extra".to_owned()),
        command: None,
        focus: true,
      })
    else {
      panic!("tab create should return the new Tab id");
    };
    let tabs = request(&mut client, 6, HeadlessRequest::TabList {
      workspace_id: Some(project_workspace.clone()),
    })
    .expect("list Tabs");
    let HeadlessResult::Tabs(tabs) = tabs else {
      panic!("tab list should return tab data");
    };
    assert!(
      tabs
        .iter()
        .any(|tab| tab.id == extra_tab && tab.name == "extra")
    );
    assert_eq!(
      request(&mut client, 7, HeadlessRequest::TabRename {
        id: Some(extra_tab.clone()),
        name: Some("renamed-tab".to_owned()),
      }),
      Ok(HeadlessResult::Accepted)
    );
    assert_eq!(
      request(&mut client, 8, HeadlessRequest::TabFocus {
        id: Some(extra_tab.clone()),
        index: None,
        workspace_id: None,
      }),
      Ok(HeadlessResult::Accepted)
    );
    assert_eq!(
      request(&mut client, 13, HeadlessRequest::TabFocus {
        id: None,
        index: Some(1),
        workspace_id: Some(project_workspace.clone()),
      }),
      Ok(HeadlessResult::Accepted)
    );
    assert_eq!(
      request(&mut client, 9, HeadlessRequest::TabRemove {
        id: Some(extra_tab.clone()),
      }),
      Ok(HeadlessResult::Accepted)
    );

    let (mut attached, _, _) =
      connect_test_client(&endpoint, Some("headless".to_owned()), Viewport {
        rows: 24,
        columns: 80,
      });
    assert_eq!(
      request(&mut client, 10, HeadlessRequest::SessionRename {
        id: Some(session_id.clone()),
        name: "renamed".to_owned(),
      },),
      Ok(HeadlessResult::Accepted)
    );
    let workspaces = request(&mut client, 11, HeadlessRequest::WorkspaceList {
      session_id: Some(session_id.clone()),
    })
    .expect("list Workspaces after Session rename");
    let HeadlessResult::Workspaces(workspaces) = workspaces else {
      panic!("workspace list should return workspace data");
    };
    assert_eq!(workspaces[0].name, "project");
    assert_eq!(read_state_with_session_name(&mut attached, "renamed").number, "renamed");

    assert_eq!(request(&mut client, 12, HeadlessRequest::StopServer), Ok(HeadlessResult::Accepted));
    drop(attached);
    drop(client);
    server
      .join()
      .expect("Server terminates after headless stop");
  }

  #[test]
  fn headless_last_requests_toggle_focus_and_warn_when_unchanged() {
    let _spawn_guard = crate::shell::test_spawn_lock();
    let endpoint = Endpoint::try_new(Some(&format!("headless-last-test-{}", std::process::id())))
      .expect("test endpoint");
    let server_endpoint = endpoint.clone();
    let server = thread::spawn(move || run(server_endpoint).expect("server loop"));
    let mut client = connect_for_hello(&endpoint);
    let directory = std::env::current_dir().expect("current directory");
    write_frame(
      &mut client,
      &ClientMessage::HeadlessHello(HeadlessHello {
        protocol_version: zmux::protocol::PROTOCOL_VERSION,
        working_directory: directory.clone(),
        shell: test_shell(),
        environment: test_environment(),
      }),
    )
    .expect("send headless hello");

    let request =
      |client: &mut interprocess::local_socket::prelude::LocalSocketStream, id, request| {
        write_frame(client, &ClientMessage::HeadlessRequest { id, request })
          .expect("send headless request");
        match read_frame::<_, ServerMessage>(client).expect("read headless reply") {
          ServerMessage::HeadlessReply {
            id: reply_id,
            result,
          } if reply_id == id => result,
          message => panic!("unexpected headless response: {message:?}"),
        }
      };

    let Ok(HeadlessResult::Created(session_id)) =
      request(&mut client, 1, HeadlessRequest::SessionCreate {
        name: Some("last".to_owned()),
        workspace_name: Some("project".to_owned()),
      })
    else {
      panic!("session create should return the new Session id");
    };
    assert!(matches!(
      request(&mut client, 2, HeadlessRequest::WorkspaceCreate {
        session_id: Some(session_id.clone()),
        name: Some("other".to_owned()),
        working_directory: directory,
        focus: true,
      }),
      Ok(HeadlessResult::Created(_))
    ));
    let Ok(HeadlessResult::Workspaces(workspaces)) =
      request(&mut client, 14, HeadlessRequest::WorkspaceList {
        session_id: Some(session_id.clone()),
      })
    else {
      panic!("workspace list should return workspace data");
    };
    let project = workspaces[0].id.clone();
    assert_eq!(
      request(&mut client, 3, HeadlessRequest::WorkspaceLast {
        session_id: Some(session_id.clone()),
      }),
      Ok(HeadlessResult::Accepted)
    );
    assert_eq!(
      request(&mut client, 4, HeadlessRequest::WorkspaceLast {
        session_id: Some(session_id.clone()),
      }),
      Ok(HeadlessResult::Accepted)
    );

    assert_eq!(
      request(&mut client, 5, HeadlessRequest::TabLast {
        workspace_id: Some(project.clone()),
      }),
      Ok(HeadlessResult::Warning("No previous Tab in this Workspace".to_owned()))
    );
    let Ok(HeadlessResult::Created(second)) = request(&mut client, 6, HeadlessRequest::TabCreate {
      workspace_id: Some(project.clone()),
      name: Some("second".to_owned()),
      command: None,
      focus: true,
    }) else {
      panic!("tab create should return the new Tab id");
    };
    assert_eq!(
      request(&mut client, 7, HeadlessRequest::TabLast {
        workspace_id: Some(project.clone()),
      }),
      Ok(HeadlessResult::Accepted)
    );
    assert_eq!(
      request(&mut client, 8, HeadlessRequest::TabRemove { id: Some(second) }),
      Ok(HeadlessResult::Accepted)
    );
    assert_eq!(
      request(&mut client, 9, HeadlessRequest::TabLast {
        workspace_id: Some(project.clone()),
      }),
      Ok(HeadlessResult::Warning("The previous Tab was removed".to_owned()))
    );

    assert!(
      request(&mut client, 10, HeadlessRequest::WorkspaceLast {
        session_id: Some("missing".to_owned()),
      })
      .is_err()
    );
    assert!(
      request(&mut client, 11, HeadlessRequest::TabLast {
        workspace_id: Some("last".to_owned()),
      })
      .is_err()
    );

    assert_eq!(request(&mut client, 12, HeadlessRequest::StopServer), Ok(HeadlessResult::Accepted));
    drop(client);
    server
      .join()
      .expect("Server terminates after headless stop");
  }

  #[test]
  fn headless_background_creates_do_not_steal_focus() {
    let _spawn_guard = crate::shell::test_spawn_lock();
    let endpoint =
      Endpoint::try_new(Some(&format!("headless-background-test-{}", std::process::id())))
        .expect("test endpoint");
    let server_endpoint = endpoint.clone();
    let server = thread::spawn(move || run(server_endpoint).expect("server loop"));
    let mut client = connect_for_hello(&endpoint);
    let directory = std::env::current_dir().expect("current directory");
    write_frame(
      &mut client,
      &ClientMessage::HeadlessHello(HeadlessHello {
        protocol_version: zmux::protocol::PROTOCOL_VERSION,
        working_directory: directory.clone(),
        shell: test_shell(),
        environment: test_environment(),
      }),
    )
    .expect("send headless hello");
    let request =
      |client: &mut interprocess::local_socket::prelude::LocalSocketStream, id, request| {
        write_frame(client, &ClientMessage::HeadlessRequest { id, request })
          .expect("send headless request");
        match read_frame::<_, ServerMessage>(client).expect("read headless reply") {
          ServerMessage::HeadlessReply {
            id: reply_id,
            result,
          } if reply_id == id => result,
          message => panic!("unexpected headless response: {message:?}"),
        }
      };
    let Ok(HeadlessResult::Created(session_id)) =
      request(&mut client, 1, HeadlessRequest::SessionCreate {
        name: Some("background".to_owned()),
        workspace_name: Some("project".to_owned()),
      })
    else {
      panic!("session create should return the new Session id");
    };
    let Ok(HeadlessResult::Workspaces(workspaces)) =
      request(&mut client, 2, HeadlessRequest::WorkspaceList {
        session_id: Some(session_id.clone()),
      })
    else {
      panic!("workspace list should return workspace data");
    };
    let project = workspaces[0].id.clone();
    assert!(workspaces[0].active);
    // Background WorkspaceCreate leaves the active Workspace alone.
    let Ok(HeadlessResult::Created(other)) =
      request(&mut client, 3, HeadlessRequest::WorkspaceCreate {
        session_id: Some(session_id.clone()),
        name: Some("other".to_owned()),
        working_directory: directory.clone(),
        focus: false,
      })
    else {
      panic!("workspace create should return the new Workspace id");
    };
    let Ok(HeadlessResult::Workspaces(workspaces)) =
      request(&mut client, 4, HeadlessRequest::WorkspaceList {
        session_id: Some(session_id.clone()),
      })
    else {
      panic!("workspace list should return workspace data");
    };
    assert!(
      workspaces
        .iter()
        .find(|w| w.id == project)
        .expect("project")
        .active
    );
    assert!(
      !workspaces
        .iter()
        .find(|w| w.id == other)
        .expect("other")
        .active
    );
    // Background TabCreate in a non-active Workspace neither switches
    // Workspace nor activates the Tab within its Workspace.
    let Ok(HeadlessResult::Created(background)) =
      request(&mut client, 5, HeadlessRequest::TabCreate {
        workspace_id: Some(other.clone()),
        name: Some("background".to_owned()),
        command: None,
        focus: false,
      })
    else {
      panic!("tab create should return the new Tab id");
    };
    let Ok(HeadlessResult::Tabs(tabs)) = request(&mut client, 6, HeadlessRequest::TabList {
      workspace_id: Some(other.clone()),
    }) else {
      panic!("tab list should return tab data");
    };
    assert!(
      !tabs
        .iter()
        .find(|t| t.id == background)
        .expect("background")
        .active
    );
    let Ok(HeadlessResult::Workspaces(workspaces)) =
      request(&mut client, 7, HeadlessRequest::WorkspaceList {
        session_id: Some(session_id.clone()),
      })
    else {
      panic!("workspace list should return workspace data");
    };
    assert!(
      workspaces
        .iter()
        .find(|w| w.id == project)
        .expect("project")
        .active
    );
    // Background TabCreate in the active Workspace leaves its active Tab alone.
    let Ok(HeadlessResult::Tabs(before)) = request(&mut client, 8, HeadlessRequest::TabList {
      workspace_id: Some(project.clone()),
    }) else {
      panic!("tab list should return tab data");
    };
    let active_before = before
      .iter()
      .find(|t| t.active)
      .expect("active tab")
      .id
      .clone();
    let Ok(HeadlessResult::Created(extra)) = request(&mut client, 9, HeadlessRequest::TabCreate {
      workspace_id: Some(project.clone()),
      name: Some("extra".to_owned()),
      command: None,
      focus: false,
    }) else {
      panic!("tab create should return the new Tab id");
    };
    let Ok(HeadlessResult::Tabs(tabs)) = request(&mut client, 10, HeadlessRequest::TabList {
      workspace_id: Some(project.clone()),
    }) else {
      panic!("tab list should return tab data");
    };
    assert_eq!(tabs.iter().find(|t| t.active).expect("active tab").id, active_before);
    assert!(!tabs.iter().find(|t| t.id == extra).expect("extra").active);
    // focus: true restores the old foreground behaviour.
    let Ok(HeadlessResult::Created(foreground)) =
      request(&mut client, 11, HeadlessRequest::TabCreate {
        workspace_id: Some(other.clone()),
        name: Some("foreground".to_owned()),
        command: None,
        focus: true,
      })
    else {
      panic!("tab create should return the new Tab id");
    };
    let Ok(HeadlessResult::Tabs(tabs)) = request(&mut client, 12, HeadlessRequest::TabList {
      workspace_id: Some(other.clone()),
    }) else {
      panic!("tab list should return tab data");
    };
    assert!(
      tabs
        .iter()
        .find(|t| t.id == foreground)
        .expect("foreground")
        .active
    );
    let Ok(HeadlessResult::Workspaces(workspaces)) =
      request(&mut client, 13, HeadlessRequest::WorkspaceList {
        session_id: Some(session_id),
      })
    else {
      panic!("workspace list should return workspace data");
    };
    assert!(
      workspaces
        .iter()
        .find(|w| w.id == other)
        .expect("other")
        .active
    );
    assert_eq!(request(&mut client, 14, HeadlessRequest::StopServer), Ok(HeadlessResult::Accepted));
    drop(client);
    server
      .join()
      .expect("Server terminates after headless stop");
  }

  #[test]
  fn tab_environment_identifies_the_tab() {
    let base = vec![(std::ffi::OsString::from("PATH"), std::ffi::OsString::from("/usr/bin:/bin"))];
    let environment = tab_environment(&base, 7, 8, 9);
    let get = |key: &str| {
      environment
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.to_string_lossy().into_owned())
    };
    assert_eq!(get("ZMUX_SESSION").as_deref(), Some("7"));
    assert_eq!(get("ZMUX_WORKSPACE").as_deref(), Some("8"));
    assert_eq!(get("ZMUX_TAB").as_deref(), Some("9"));
    assert_eq!(get("TERM_PROGRAM").as_deref(), Some("zmux"));
    let bin_dir = std::env::current_exe()
      .expect("current exe")
      .parent()
      .expect("bin dir")
      .to_string_lossy()
      .into_owned();
    assert_eq!(get("PATH").as_deref(), Some(format!("{bin_dir}:/usr/bin:/bin").as_str()));
    assert!(get("ZMUX_BIN_DIR").is_some());
  }

  // Command Tabs need a Unix shell; Windows CI covers the rest of the suite.
  #[cfg(unix)]
  #[test]
  fn command_tabs_are_retained_after_exit_and_evicted_fifo() {
    use std::time::Instant;
    let _spawn_guard = crate::shell::test_spawn_lock();
    let endpoint = Endpoint::try_new(Some(&format!("command-tab-test-{}", std::process::id())))
      .expect("test endpoint");
    let server_endpoint = endpoint.clone();
    let server = thread::spawn(move || run(server_endpoint).expect("server loop"));
    let mut client = connect_for_hello(&endpoint);
    write_frame(
      &mut client,
      &ClientMessage::HeadlessHello(HeadlessHello {
        protocol_version: zmux::protocol::PROTOCOL_VERSION,
        working_directory: std::env::current_dir().expect("current directory"),
        shell: test_shell(),
        environment: test_environment(),
      }),
    )
    .expect("send headless hello");
    let request =
      |client: &mut interprocess::local_socket::prelude::LocalSocketStream, id, request| {
        write_frame(client, &ClientMessage::HeadlessRequest { id, request })
          .expect("send headless request");
        match read_frame::<_, ServerMessage>(client).expect("read headless reply") {
          ServerMessage::HeadlessReply {
            id: reply_id,
            result,
          } if reply_id == id => result.expect("headless request"),
          other => panic!("unexpected server response: {other:?}"),
        }
      };
    let HeadlessResult::Created(session_id) =
      request(&mut client, 1, HeadlessRequest::SessionCreate {
        name: Some("commands".to_owned()),
        workspace_name: Some("main".to_owned()),
      })
    else {
      panic!("session create should return the Session id");
    };
    let HeadlessResult::Workspaces(workspaces) =
      request(&mut client, 2, HeadlessRequest::WorkspaceList {
        session_id: Some(session_id),
      })
    else {
      panic!("workspace list should return workspace data");
    };
    let workspace_id = workspaces[0].id.clone();
    let mut created_ids = Vec::new();
    for index in 0..(MAX_EXITED_TABS_PER_WORKSPACE + 1) {
      let HeadlessResult::Created(tab_id) =
        request(&mut client, 10 + index as u64, HeadlessRequest::TabCreate {
          workspace_id: Some(workspace_id.clone()),
          name: Some(format!("cmd{index}")),
          command: Some(vec!["sh".to_owned(), "-c".to_owned(), "exit 0".to_owned()]),
          focus: false,
        })
      else {
        panic!("command tab create should return the Tab id");
      };
      created_ids.push(tab_id);
    }
    // Poll until FIFO eviction has run: more Tabs were created than the
    // retained cap, all retained Tabs have exited, and the oldest is gone.
    let deadline = Instant::now() + Duration::from_secs(15);
    let tabs = loop {
      let HeadlessResult::Tabs(tabs) = request(&mut client, 100, HeadlessRequest::TabList {
        workspace_id: Some(workspace_id.clone()),
      }) else {
        panic!("tab list should return tab data");
      };
      let exited = tabs.iter().filter(|tab| tab.exit_code.is_some()).count();
      // The Workspace also holds the Session's initial shell Tab, which
      // never exits, so total Tabs are one more than the retained cap.
      if exited == MAX_EXITED_TABS_PER_WORKSPACE && tabs.iter().all(|tab| tab.id != created_ids[0])
      {
        break tabs;
      }
      assert!(Instant::now() < deadline, "timed out waiting for eviction: {tabs:?}");
      thread::sleep(Duration::from_millis(50));
    };
    assert!(
      tabs
        .iter()
        .filter(|tab| tab.exit_code.is_some())
        .all(|tab| tab.exit_code == Some(0)),
      "retained Tabs should all have exit code 0: {tabs:?}"
    );
    assert!(
      tabs.iter().all(|tab| tab.id != created_ids[0]),
      "oldest exited Tab should be evicted: {tabs:?}"
    );
    assert!(
      tabs
        .iter()
        .any(|tab| tab.id == *created_ids.last().expect("created Tabs")),
      "newest Tab should be retained: {tabs:?}"
    );
    // Capture still works on a retained, exited Tab.
    let retained = tabs
      .iter()
      .find(|tab| tab.exit_code.is_some())
      .expect("an exited Tab")
      .id
      .clone();
    assert!(matches!(
      request(
        &mut client,
        200,
        HeadlessRequest::TabCapture {
          id: Some(retained.clone()),
          trim: true,
          unwrap: false,
        },
      ),
      HeadlessResult::Captured(ref capture) if capture.exit_code == Some(0)
    ));
    assert_eq!(request(&mut client, 300, HeadlessRequest::StopServer), HeadlessResult::Accepted);
    drop(client);
    server
      .join()
      .expect("Server terminates after headless stop");
  }
}

impl ServerState {
  pub(super) fn handle_headless_request(
    &mut self,
    connection_id: u64,
    request_id: u64,
    request: HeadlessRequest,
  ) -> Result<(), Box<dyn std::error::Error>> {
    let Some(connection) = self.headless.get(&connection_id) else {
      return Ok(());
    };
    let sender = connection.sender.clone();
    let result: Result<HeadlessResult, String> = (|| match request {
      HeadlessRequest::SessionList => Ok(HeadlessResult::Sessions(self.headless_sessions())),
      HeadlessRequest::StopServer => {
        self.stop_server();
        Ok(HeadlessResult::Accepted)
      }
      HeadlessRequest::SessionCreate {
        name,
        workspace_name,
      } => {
        if let Some(name) = &name {
          Self::validate_name(name)?;
        }
        if let Some(name) = &workspace_name {
          Self::validate_name(name)?;
        }
        let (working_directory, shell, environment) = {
          let connection = self
            .headless
            .get(&connection_id)
            .ok_or("headless connection closed")?;
          (
            connection.working_directory.clone(),
            connection.shell.executable.clone(),
            connection.shell.environment.clone(),
          )
        };
        self
          .create_session(
            name.unwrap_or_default(),
            &working_directory,
            &shell,
            &environment,
            Viewport {
              rows: 24,
              columns: 80,
            },
            workspace_name,
          )
          .map_err(|error| error.to_string())
          .and_then(|name| {
            self
              .session(&name)
              .map(|session| HeadlessResult::Created(session.id.to_string()))
              .ok_or_else(|| "Session was not created".to_owned())
          })
      }
      HeadlessRequest::SessionRename { id, name } => self.headless_rename_session(id, name),
      HeadlessRequest::SessionRemove { id } => self.headless_remove_session(id),
      HeadlessRequest::SessionFocus { .. } => {
        Err("cmd.session.focus is a TUI Client operation and is unavailable headlessly".to_owned())
      }
      HeadlessRequest::WorkspaceCreate {
        session_id,
        name,
        working_directory,
        focus,
      } => self.headless_create_workspace(session_id, name, working_directory, focus),
      HeadlessRequest::WorkspaceList { session_id } => self.headless_workspace_list(session_id),
      HeadlessRequest::WorkspaceRename { id, name } => self.headless_workspace_rename(id, name),
      HeadlessRequest::WorkspaceSetCwd {
        id,
        working_directory,
      } => self.headless_workspace_setcwd(id, working_directory),
      HeadlessRequest::WorkspaceFocus { id } => self.headless_workspace_focus(id),
      HeadlessRequest::WorkspaceLast { session_id } => self.headless_workspace_last(session_id),
      HeadlessRequest::WorkspaceRemove { id } => self.headless_workspace_remove(id),
      HeadlessRequest::TabCreate {
        workspace_id,
        name,
        command,
        focus,
      } => self.headless_create_tab(workspace_id, name, command, focus),
      HeadlessRequest::TabList { workspace_id } => self.headless_tab_list(workspace_id),
      HeadlessRequest::TabRename { id, name } => self.headless_tab_rename(id, name),
      HeadlessRequest::TabFocus {
        id,
        index,
        workspace_id,
      } => self.headless_tab_focus(id, index, workspace_id),
      HeadlessRequest::TabLast { workspace_id } => self.headless_tab_last(workspace_id),
      HeadlessRequest::TabRemove { id } => self.headless_tab_remove(id),
      HeadlessRequest::TabMove { id, index } => self.headless_tab_move(id, index),
      HeadlessRequest::TabSend { id, text, submit } => self.headless_tab_send(id, text, submit),
      HeadlessRequest::TabInspect { id } => self.headless_tab_inspect(id),
      HeadlessRequest::TabSendKey { id, keys } => self.headless_tab_send_key(id, keys),
      HeadlessRequest::TabCapture { id, trim, unwrap } => {
        self.headless_tab_capture(id, trim, unwrap)
      }
    })();
    sender.send(ServerMessage::HeadlessReply {
      id: request_id,
      result,
    })?;
    Ok(())
  }

  pub(super) fn headless_sessions(&self) -> Vec<HeadlessSession> {
    self
      .sessions
      .iter()
      .map(|session| HeadlessSession {
        id: session.id.to_string(),
        name: session.model.name().get().to_owned(),
        workspaces: session.model.workspaces().len(),
        tabs: session.tabs.len(),
      })
      .collect()
  }

  pub(super) fn validate_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.contains(':') {
      return Err("names must be non-empty and must not contain ':'".to_owned());
    }
    Ok(())
  }

  pub(super) fn headless_rename_session(
    &mut self,
    id: Option<String>,
    name: String,
  ) -> Result<HeadlessResult, String> {
    let id = Self::parse_runtime_target(id, "Session")?;
    let old = self
      .session_name_for_id(id)
      .ok_or_else(|| format!("Session {id} does not exist"))?;
    Self::validate_name(&name)?;
    if old != name
      && self
        .sessions
        .iter()
        .any(|session| session.model.name().get() == name)
    {
      return Err(format!("Session {name} already exists"));
    }
    let session = self
      .session_mut(&old)
      .ok_or_else(|| format!("Session {old} does not exist"))?;
    session.model.set_name(SessionName::new(name.clone()));
    for client in self.clients.values_mut() {
      if client.session_name == old {
        client.session_name.clone_from(&name);
      }
    }
    self.broadcast_state(&name)?;
    Ok(HeadlessResult::Accepted)
  }

  pub(super) fn headless_remove_session(
    &mut self,
    id: Option<String>,
  ) -> Result<HeadlessResult, String> {
    let id = Self::parse_runtime_target(id, "Session")?;
    let name = self
      .session_name_for_id(id)
      .ok_or_else(|| format!("Session {id} does not exist"))?;
    self
      .close_session(&name)
      .map_err(|error| error.to_string())?;
    Ok(HeadlessResult::Accepted)
  }

  pub(super) fn headless_create_workspace(
    &mut self,
    session_id: Option<String>,
    name: Option<String>,
    directory: PathBuf,
    focus: bool,
  ) -> Result<HeadlessResult, String> {
    let session_id = Self::parse_runtime_target(session_id, "Session")?;
    let session = self
      .session_name_for_id(session_id)
      .ok_or_else(|| format!("Session {session_id} does not exist"))?;
    if let Some(name) = &name {
      Self::validate_name(name)?;
    }
    let workspace_id = self.create_workspace(&session, directory, name, focus)?;
    Ok(HeadlessResult::Created(workspace_id.get().to_string()))
  }

  pub(super) fn parse_runtime_target(id: Option<String>, label: &str) -> Result<u64, String> {
    let value = id.ok_or_else(|| format!("{label} target is required in headless mode"))?;
    value
      .parse()
      .map_err(|_| format!("{label} ID must be a numeric identifier"))
  }

  fn session_name_for_id(&self, id: u64) -> Option<String> {
    self
      .sessions
      .iter()
      .find(|session| session.id == id)
      .map(|session| session.model.name().get().to_owned())
  }

  /// Returns the Session name and Workspace identifier for a Workspace id.
  fn workspace_location(&self, id: u64) -> Option<(String, WorkspaceId)> {
    self.sessions.iter().find_map(|session| {
      session
        .model
        .workspaces()
        .iter()
        .find(|workspace| workspace.id().get() == id)
        .map(|workspace| (session.model.name().get().to_owned(), workspace.id()))
    })
  }

  /// Returns the Session name, Workspace identifier, and Tab identifier for a Tab id.
  fn tab_location(&self, id: u64) -> Option<(String, WorkspaceId, TabId)> {
    self.sessions.iter().find_map(|session| {
      session.model.workspaces().iter().find_map(|workspace| {
        workspace
          .tabs()
          .iter()
          .find(|tab| tab.get() == id)
          .map(|tab| (session.model.name().get().to_owned(), workspace.id(), *tab))
      })
    })
  }

  pub(super) fn headless_workspace_list(
    &self,
    session_id: Option<String>,
  ) -> Result<HeadlessResult, String> {
    let session_id = Self::parse_runtime_target(session_id, "Session")?;
    let session_name = self
      .session_name_for_id(session_id)
      .ok_or_else(|| format!("Session {session_id} does not exist"))?;
    let session = self
      .session(&session_name)
      .ok_or_else(|| format!("Session {session_id} does not exist"))?;
    Ok(HeadlessResult::Workspaces(
      session
        .model
        .workspaces()
        .iter()
        .map(|workspace| HeadlessWorkspace {
          id: workspace.id().get().to_string(),
          name: workspace.name().into_owned(),
          working_directory: workspace.working_directory().to_path_buf(),
          active: session.model.active_workspace_id() == Some(workspace.id()),
        })
        .collect(),
    ))
  }

  pub(super) fn headless_workspace_rename(
    &mut self,
    id: Option<String>,
    name: String,
  ) -> Result<HeadlessResult, String> {
    Self::validate_name(&name)?;
    let id = Self::parse_runtime_target(id, "Workspace")?;
    let (session_id, workspace_id) = self
      .workspace_location(id)
      .ok_or_else(|| format!("Workspace {id} does not exist"))?;
    if self.session(&session_id).is_some_and(|session| {
      session
        .model
        .workspaces()
        .iter()
        .any(|workspace| workspace.id() != workspace_id && workspace.name() == name)
    }) {
      return Err(format!("Workspace {name} already exists"));
    }
    let session = self
      .session_mut(&session_id)
      .ok_or("Session no longer exists")?;
    session
      .model
      .workspace_mut(workspace_id)
      .ok_or("Workspace does not exist")?
      .set_name(Some(name));
    self.broadcast_state(&session_id)?;
    Ok(HeadlessResult::Accepted)
  }

  pub(super) fn headless_workspace_setcwd(
    &mut self,
    id: Option<String>,
    directory: PathBuf,
  ) -> Result<HeadlessResult, String> {
    if !directory.is_dir() {
      return Err(format!("working directory does not exist: {}", directory.display()));
    }
    let id = Self::parse_runtime_target(id, "Workspace")?;
    let (session_id, workspace_id) = self
      .workspace_location(id)
      .ok_or("Workspace does not exist")?;
    let session = self
      .session_mut(&session_id)
      .ok_or("Session does not exist")?;
    session
      .model
      .workspace_mut(workspace_id)
      .ok_or("Workspace does not exist")?
      .set_working_directory(directory);
    self.broadcast_state(&session_id)?;
    Ok(HeadlessResult::Accepted)
  }

  pub(super) fn headless_workspace_focus(
    &mut self,
    id: Option<String>,
  ) -> Result<HeadlessResult, String> {
    let id = Self::parse_runtime_target(id, "Workspace")?;
    let (session_id, workspace_id) = self
      .workspace_location(id)
      .ok_or("Workspace does not exist")?;
    self
      .session_mut(&session_id)
      .ok_or("Session does not exist")?
      .model
      .select_workspace(workspace_id);
    self.broadcast_state(&session_id)?;
    Ok(HeadlessResult::Accepted)
  }

  pub(super) fn headless_workspace_remove(
    &mut self,
    id: Option<String>,
  ) -> Result<HeadlessResult, String> {
    let id = Self::parse_runtime_target(id, "Workspace")?;
    let (session_id, workspace_id) = self
      .workspace_location(id)
      .ok_or("Workspace does not exist")?;
    let tabs = self
      .session(&session_id)
      .and_then(|session| {
        session
          .model
          .workspaces()
          .iter()
          .find(|workspace| workspace.id() == workspace_id)
          .map(|workspace| workspace.tabs().to_vec())
      })
      .ok_or("Workspace does not exist")?;
    let outcome = self
      .session_mut(&session_id)
      .ok_or("Session does not exist")?
      .model
      .close_workspace(workspace_id);
    if let Some(session) = self.session_mut(&session_id) {
      for tab in tabs {
        session.tabs.remove(&tab);
      }
    }
    if outcome == SessionTabCloseOutcome::SessionClosed {
      self
        .close_session(&session_id)
        .map_err(|error| error.to_string())?;
    } else {
      self.broadcast_state(&session_id)?;
    }
    Ok(HeadlessResult::Accepted)
  }

  pub(super) fn headless_create_tab(
    &mut self,
    workspace_id: Option<String>,
    name: Option<String>,
    command: Option<Vec<String>>,
    focus: bool,
  ) -> Result<HeadlessResult, String> {
    let workspace_id = Self::parse_runtime_target(workspace_id, "Workspace")?;
    let (session_id, id) = self
      .workspace_location(workspace_id)
      .ok_or("Workspace does not exist")?;
    if focus {
      self
        .session_mut(&session_id)
        .ok_or("Session does not exist")?
        .model
        .select_workspace(id);
    }
    // Pass the target Workspace explicitly: background creation must not
    // rely on selecting it (which would steal focus) to find it.
    let tab_id = self.create_tab(
      &session_id,
      Some(id),
      name.filter(|name| !name.is_empty()),
      command,
      focus,
    )?;
    Ok(HeadlessResult::Created(tab_id.get().to_string()))
  }

  pub(super) fn headless_tab_list(
    &self,
    workspace_id: Option<String>,
  ) -> Result<HeadlessResult, String> {
    let workspace_id = Self::parse_runtime_target(workspace_id, "Workspace")?;
    let (session_id, workspace_id) = self
      .workspace_location(workspace_id)
      .ok_or("Workspace does not exist")?;
    let session = self.session(&session_id).ok_or("Session does not exist")?;
    let workspace = session
      .model
      .workspaces()
      .iter()
      .find(|workspace| workspace.id() == workspace_id)
      .ok_or("Workspace does not exist")?;
    Ok(HeadlessResult::Tabs(
      workspace
        .tabs()
        .iter()
        .filter_map(|id| session.tabs.get(id))
        .map(|tab| HeadlessTab {
          id: tab.id.get().to_string(),
          name: tab.name.clone().unwrap_or_default(),
          process: tab.process.clone(),
          directory: tab.directory.clone(),
          exit_code: tab.exit_code,
          active: workspace.active_tab() == Some(tab.id),
          program_status: tab.program_status.clone(),
        })
        .collect(),
    ))
  }

  pub(super) fn headless_tab_rename(
    &mut self,
    id: Option<String>,
    name: Option<String>,
  ) -> Result<HeadlessResult, String> {
    let id = Self::parse_runtime_target(id, "Tab")?;
    let (session_id, _, tab_id) = self.tab_location(id).ok_or("Tab does not exist")?;
    let session = self
      .session_mut(&session_id)
      .ok_or("Session does not exist")?;
    session
      .tabs
      .get_mut(&tab_id)
      .ok_or("Tab does not exist")?
      .name = name.filter(|name| !name.is_empty());
    self.broadcast_state(&session_id)?;
    Ok(HeadlessResult::Accepted)
  }

  pub(super) fn headless_workspace_last(
    &mut self,
    session_id: Option<String>,
  ) -> Result<HeadlessResult, String> {
    let session_id = Self::parse_runtime_target(session_id, "Session")?;
    let session_name = self
      .session_name_for_id(session_id)
      .ok_or_else(|| format!("Session {session_id} does not exist"))?;
    Ok(
      self
        .focus_last_workspace(&session_name)?
        .map_or(HeadlessResult::Accepted, HeadlessResult::Warning),
    )
  }

  pub(super) fn headless_tab_last(
    &mut self,
    workspace_id: Option<String>,
  ) -> Result<HeadlessResult, String> {
    let workspace_id = Self::parse_runtime_target(workspace_id, "Workspace")?;
    let (session_id, workspace_id) = self
      .workspace_location(workspace_id)
      .ok_or("Workspace does not exist")?;
    Ok(
      self
        .focus_last_tab(&session_id, workspace_id)?
        .map_or(HeadlessResult::Accepted, HeadlessResult::Warning),
    )
  }

  pub(super) fn headless_tab_focus(
    &mut self,
    id: Option<String>,
    index: Option<usize>,
    workspace_id: Option<String>,
  ) -> Result<HeadlessResult, String> {
    let (session_id, workspace_id, tab_id) = match (id, index) {
      (Some(id), None) => {
        let id = Self::parse_runtime_target(Some(id), "Tab")?;
        self.tab_location(id).ok_or("Tab does not exist")?
      }
      (None, Some(index)) => {
        let workspace_id = Self::parse_runtime_target(workspace_id, "Workspace")?;
        let (session_id, workspace_id) = self
          .workspace_location(workspace_id)
          .ok_or("Workspace does not exist")?;
        let tab_id = self
          .session(&session_id)
          .and_then(|session| {
            session
              .model
              .workspaces()
              .iter()
              .find(|workspace| workspace.id() == workspace_id)
              .and_then(|workspace| workspace.tab_at_index(index))
          })
          .ok_or("Tab does not exist")?;
        (session_id, workspace_id, tab_id)
      }
      _ => return Err("tab focus requires exactly one of id or index".to_owned()),
    };
    let session = self
      .session_mut(&session_id)
      .ok_or("Session does not exist")?;
    session.model.select_workspace(workspace_id);
    session.model.select_tab(tab_id);
    self.broadcast_state(&session_id)?;
    Ok(HeadlessResult::Accepted)
  }

  pub(super) fn headless_tab_move(
    &mut self,
    id: Option<String>,
    index: i64,
  ) -> Result<HeadlessResult, String> {
    let id = Self::parse_runtime_target(id, "Tab")?;
    let (session_id, _, tab_id) = self.tab_location(id).ok_or("Tab does not exist")?;
    let changes = self
      .session_mut(&session_id)
      .ok_or("Session does not exist")?
      .model
      .move_tab(tab_id, index)
      .map_err(|error| error.to_string())?;
    if !changes.is_empty() {
      self.broadcast_state(&session_id)?;
    }
    Ok(HeadlessResult::Accepted)
  }

  /// Queues text for a Tab's PTY. Returns a warning instead of queueing when the Tab's process has exited.
  fn send_text_to_tab(&mut self, id: u64, text: &str) -> Result<Option<String>, String> {
    let (session_id, _, tab_id) = self
      .tab_location(id)
      .ok_or_else(|| format!("Tab {id} does not exist"))?;
    let pending = self.pending_text.clone();
    let tab = self
      .session_mut(&session_id)
      .and_then(|session| session.tabs.get_mut(&tab_id))
      .ok_or_else(|| format!("Tab {id} does not exist"))?;
    if tab.exit_code.is_some() {
      return Ok(Some("The Tab's process has exited; text was not sent".to_owned()));
    }
    tab.pane.queue_text(text, &pending)?;
    Ok(None)
  }

  fn send_tab_request(&mut self, client_id: u64, id: u64, text: &str) -> Result<(), String> {
    let warning = self.send_text_to_tab(id, text)?;
    self.send_warning(client_id, warning)
  }

  pub(super) fn headless_tab_send(
    &mut self,
    id: Option<String>,
    text: String,
    submit: bool,
  ) -> Result<HeadlessResult, String> {
    let id = Self::parse_runtime_target(id, "Tab")?;
    let text = if submit {
      // Paste and Enter as one queued unit: drop one trailing newline,
      // then append Enter, so a piped line is submitted exactly once.
      let mut text = text.strip_suffix('\n').unwrap_or(&text).to_owned();
      text.push('\n');
      text
    } else {
      text
    };
    Ok(
      self
        .send_text_to_tab(id, &text)?
        .map_or(HeadlessResult::Accepted, HeadlessResult::Warning),
    )
  }

  fn headless_tab_inspect(&self, id: Option<String>) -> Result<HeadlessResult, String> {
    let id = Self::parse_runtime_target(id, "Tab")?;
    let (session_id, workspace_id, tab_id) = self.tab_location(id).ok_or("Tab does not exist")?;
    let session = self.session(&session_id).ok_or("Session does not exist")?;
    let tab = session.tabs.get(&tab_id).ok_or("Tab does not exist")?;
    let active = session
      .model
      .workspaces()
      .iter()
      .find(|workspace| workspace.id() == workspace_id)
      .and_then(|workspace| workspace.active_tab())
      == Some(tab_id);
    Ok(HeadlessResult::Tab(HeadlessTab {
      id: tab.id.get().to_string(),
      name: tab.name.clone().unwrap_or_default(),
      process: tab.process.clone(),
      directory: tab.directory.clone(),
      exit_code: tab.exit_code,
      active,
      program_status: tab.program_status.clone(),
    }))
  }

  fn headless_tab_send_key(
    &mut self,
    id: Option<String>,
    keys: Vec<String>,
  ) -> Result<HeadlessResult, String> {
    let id = Self::parse_runtime_target(id, "Tab")?;
    let text = crate::pane::encode_key_presses(&keys)?;
    Ok(
      self
        .send_text_to_tab(id, &text)?
        .map_or(HeadlessResult::Accepted, HeadlessResult::Warning),
    )
  }

  fn headless_tab_capture(
    &self,
    id: Option<String>,
    trim: bool,
    unwrap: bool,
  ) -> Result<HeadlessResult, String> {
    let id = Self::parse_runtime_target(id, "Tab")?;
    let (session_id, _, tab_id) = self.tab_location(id).ok_or("Tab does not exist")?;
    let tab = self
      .session(&session_id)
      .and_then(|session| session.tabs.get(&tab_id))
      .ok_or("Tab does not exist")?;
    let (rows, columns) = tab.pane.size();
    Ok(HeadlessResult::Captured(zmux::protocol::TerminalCapture {
      text: tab.pane.capture_text(trim, unwrap),
      rows,
      columns,
      exit_code: tab.exit_code,
    }))
  }

  pub(super) fn headless_tab_remove(
    &mut self,
    id: Option<String>,
  ) -> Result<HeadlessResult, String> {
    let id = Self::parse_runtime_target(id, "Tab")?;
    let (session_id, _, tab_id) = self.tab_location(id).ok_or("Tab does not exist")?;
    let outcome = self
      .session_mut(&session_id)
      .ok_or("Session does not exist")?
      .model
      .close_tab(tab_id);
    if let Some(session) = self.session_mut(&session_id) {
      session.tabs.remove(&tab_id);
    }
    if outcome == SessionTabCloseOutcome::SessionClosed {
      self
        .close_session(&session_id)
        .map_err(|error| error.to_string())?;
    } else {
      self.broadcast_state(&session_id)?;
    }
    Ok(HeadlessResult::Accepted)
  }
}
