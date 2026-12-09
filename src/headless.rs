use std::{
  cell::RefCell,
  io,
  path::PathBuf,
  rc::Rc,
};

use interprocess::local_socket::prelude::LocalSocketStream;
use mlua::{
  Function,
  Lua,
  Result as LuaResult,
  Table,
  Value,
  Variadic,
};
use zmux::{
  protocol::{
    ClientMessage,
    HeadlessHello,
    HeadlessRequest,
    HeadlessResult,
    HeadlessSession,
    HeadlessWorkspace,
    PROTOCOL_VERSION,
    ServerMessage,
    read_frame,
    write_frame,
  },
  transport::{
    self,
    Endpoint,
  },
};

use crate::lua::{
  session_summary_to_lua,
  summaries_to_lua,
  tab_summary_to_lua,
  workspace_summary_to_lua,
};

fn log_script_error(message: &str) {
  tracing::error!(
    target: "zmux::operation",
    context = "headless.script",
    error = ?message,
    "headless script failed"
  );
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScriptInput {
  File(PathBuf),
  Source(String),
}

/// Sends one headless request on a fresh connection and returns its result.
pub fn send_request(
  endpoint: &Endpoint,
  request: HeadlessRequest,
) -> Result<HeadlessResult, Box<dyn std::error::Error>> {
  let mut stream = transport::connect(endpoint)?;
  write_frame(
    &mut stream,
    &ClientMessage::HeadlessHello(HeadlessHello {
      protocol_version: PROTOCOL_VERSION,
      working_directory: std::env::current_dir()?,
      shell: crate::shell::fallback_shell(),
      environment: std::env::vars_os().collect(),
    }),
  )?;
  write_frame(&mut stream, &ClientMessage::HeadlessRequest { id: 1, request })?;
  let response: ServerMessage = read_frame(&mut stream)?;
  match response {
    ServerMessage::HeadlessReply {
      id: 1,
      result: Ok(result),
    } => Ok(result),
    ServerMessage::HeadlessReply {
      id: 1,
      result: Err(error),
    } => Err(io::Error::other(error).into()),
    other => Err(format!("unexpected server response: {other:?}").into()),
  }
}

pub fn list_sessions(
  endpoint: &Endpoint,
) -> Result<Vec<HeadlessSession>, Box<dyn std::error::Error>> {
  match send_request(endpoint, HeadlessRequest::SessionList)? {
    HeadlessResult::Sessions(sessions) => Ok(sessions),
    other => Err(format!("unexpected server response: {other:?}").into()),
  }
}

pub fn list_workspaces(
  endpoint: &Endpoint,
  session_id: String,
) -> Result<Vec<HeadlessWorkspace>, Box<dyn std::error::Error>> {
  match send_request(endpoint, HeadlessRequest::WorkspaceList {
    session_id: Some(session_id),
  })? {
    HeadlessResult::Workspaces(workspaces) => Ok(workspaces),
    other => Err(format!("unexpected server response: {other:?}").into()),
  }
}

pub fn list_tabs(
  endpoint: &Endpoint,
  workspace_id: String,
) -> Result<Vec<zmux::protocol::HeadlessTab>, Box<dyn std::error::Error>> {
  match send_request(endpoint, HeadlessRequest::TabList {
    workspace_id: Some(workspace_id),
  })? {
    HeadlessResult::Tabs(tabs) => Ok(tabs),
    other => Err(format!("unexpected server response: {other:?}").into()),
  }
}

pub fn create_tab(
  endpoint: &Endpoint,
  workspace_id: String,
  name: Option<String>,
  command: Option<Vec<String>>,
  focus: bool,
) -> Result<String, Box<dyn std::error::Error>> {
  match send_request(endpoint, HeadlessRequest::TabCreate {
    workspace_id: Some(workspace_id),
    name,
    command,
    focus,
  })? {
    HeadlessResult::Created(id) => Ok(id),
    other => Err(format!("unexpected server response: {other:?}").into()),
  }
}

pub fn capture_tab(
  endpoint: &Endpoint,
  tab_id: String,
  trim: bool,
  unwrap: bool,
) -> Result<zmux::protocol::TerminalCapture, Box<dyn std::error::Error>> {
  match send_request(endpoint, HeadlessRequest::TabCapture {
    id: Some(tab_id),
    trim,
    unwrap,
  })? {
    HeadlessResult::Captured(capture) => Ok(capture),
    other => Err(format!("unexpected server response: {other:?}").into()),
  }
}

pub fn inspect_tab(
  endpoint: &Endpoint,
  tab_id: String,
) -> Result<zmux::protocol::HeadlessTab, Box<dyn std::error::Error>> {
  match send_request(endpoint, HeadlessRequest::TabInspect { id: Some(tab_id) })? {
    HeadlessResult::Tab(tab) => Ok(tab),
    other => Err(format!("unexpected server response: {other:?}").into()),
  }
}

pub fn wait_for_tab(
  endpoint: &Endpoint,
  tab_id: String,
  timeout_ms: Option<u64>,
) -> Result<u32, Box<dyn std::error::Error>> {
  let deadline =
    timeout_ms.map(|ms| std::time::Instant::now() + std::time::Duration::from_millis(ms));
  loop {
    let tab = inspect_tab(endpoint, tab_id.clone())?;
    if let Some(exit_code) = tab.exit_code {
      return Ok(exit_code);
    }
    if deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline) {
      return Err(format!("timed out waiting for Tab {tab_id}").into());
    }
    std::thread::sleep(std::time::Duration::from_millis(100));
  }
}

struct Executor {
  stream: LocalSocketStream,
  lua: Lua,
  g: Table,
  next_id: u64,
  connection_open: bool,
  failed: bool,
}

impl Executor {
  fn execute(
    &mut self,
    request: HeadlessRequest,
  ) -> Result<HeadlessResult, Box<dyn std::error::Error>> {
    if !self.connection_open {
      return Err("server connection closed before command was accepted".into());
    }
    let id = self.next_id;
    self.next_id = self
      .next_id
      .checked_add(1)
      .ok_or("headless request identifier exhausted")?;
    if let Err(error) =
      write_frame(&mut self.stream, &ClientMessage::HeadlessRequest { id, request })
    {
      self.connection_open = false;
      return Err(error.into());
    }
    let response = match read_frame::<_, ServerMessage>(&mut self.stream) {
      Ok(ServerMessage::HeadlessReply {
        id: reply_id,
        result,
      }) if reply_id == id => result,
      Ok(other) => {
        self.connection_open = false;
        Err(format!("unexpected server response: {other:?}"))
      }
      Err(error) => {
        self.connection_open = false;
        Err(format!("server connection failed before accepting command: {error}"))
      }
    };
    match response {
      Ok(value) => {
        self.g.set("last_error", Value::Nil)?;
        Ok(value)
      }
      Err(error) => {
        log_script_error(&error);
        eprintln!("zmux run: {error}");
        self.g.set("last_error", error.as_str())?;
        self.failed = true;
        Err(io::Error::other(error).into())
      }
    }
  }
}

type SharedExecutor = Rc<RefCell<Executor>>;

fn options(lua: &Lua, values: &Variadic<Value>) -> LuaResult<Table> {
  match values.first() {
    None | Some(Value::Nil) => lua.create_table(),
    Some(Value::Table(table)) => Ok(table.clone()),
    Some(_) => Err(mlua::Error::external("command arguments must be a table")),
  }
}

fn option_string(options: &Table, key: &str) -> LuaResult<Option<String>> {
  options.get::<Option<String>>(key)
}

fn option_callback(options: &Table) -> LuaResult<Option<Function>> {
  options.get::<Option<Function>>("callback")
}

fn option_bool(options: &Table, key: &str) -> LuaResult<bool> {
  options
    .get::<Option<bool>>(key)
    .map(|value| value.unwrap_or(false))
}

fn option_string_array(options: &Table, key: &str) -> LuaResult<Option<Vec<String>>> {
  let Some(value) = options.get::<Option<Value>>(key)? else {
    return Ok(None);
  };
  let Value::Table(table) = value else {
    return Err(mlua::Error::external(format!("'{key}' must be an array of strings")));
  };
  let mut items = Vec::new();
  for item in table.sequence_values::<String>() {
    items.push(item?);
  }
  Ok(Some(items))
}

fn required_string(options: &Table, key: &str) -> LuaResult<String> {
  option_string(options, key)?
    .ok_or_else(|| mlua::Error::external(format!("command requires '{key}'")))
}

fn run_request(
  lua: &Lua,
  executor: &SharedExecutor,
  request: HeadlessRequest,
  callback: Option<Function>,
) -> LuaResult<()> {
  let result = executor
    .borrow_mut()
    .execute(request)
    .map_err(mlua::Error::external)?;
  if let HeadlessResult::Warning(message) = &result {
    println!("{message}");
  }
  if let Some(callback) = callback {
    match result {
      HeadlessResult::Created(id) => callback.call::<()>(id)?,
      other => callback.call::<()>(result_to_lua(lua, other)?)?,
    }
  }
  Ok(())
}

fn run_list<T>(
  executor: &SharedExecutor,
  request: HeadlessRequest,
  convert: fn(&Lua, &T) -> LuaResult<Table>,
  expected: fn(HeadlessResult) -> Option<Vec<T>>,
) -> LuaResult<Table>
where
  T: Clone,
{
  let result = executor
    .borrow_mut()
    .execute(request)
    .map_err(mlua::Error::external)?;
  let lua = executor.borrow().lua.clone();
  let items = expected(result).ok_or_else(|| mlua::Error::external("unexpected list response"))?;
  summaries_to_lua(&lua, &items, convert)
}

/// Polls Tab list until the Tab's process exits. Used by `cmd.tab.wait`
/// and the CLI `tab wait`. The poll interval matches the Server's own
/// process polling so exit latency stays at one poll tick.
fn wait_for_tab_exit(
  executor: &SharedExecutor,
  workspace_id: &str,
  tab_id: &str,
  timeout_ms: Option<u64>,
) -> Result<u32, String> {
  let deadline =
    timeout_ms.map(|ms| std::time::Instant::now() + std::time::Duration::from_millis(ms));
  loop {
    let result = executor
      .borrow_mut()
      .execute(HeadlessRequest::TabList {
        workspace_id: Some(workspace_id.to_owned()),
      })
      .map_err(|error| error.to_string())?;
    let HeadlessResult::Tabs(tabs) = result else {
      return Err("unexpected Tab list response".to_owned());
    };
    let Some(tab) = tabs.iter().find(|tab| tab.id == tab_id) else {
      return Err(format!("Tab {tab_id} does not exist"));
    };
    if let Some(exit_code) = tab.exit_code {
      return Ok(exit_code);
    }
    if deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline) {
      return Err(format!("timed out waiting for Tab {tab_id}"));
    }
    std::thread::sleep(std::time::Duration::from_millis(100));
  }
}

fn result_to_lua(lua: &Lua, result: HeadlessResult) -> LuaResult<Table> {
  let values = lua.create_table()?;
  if let HeadlessResult::Sessions(items) = result {
    return summaries_to_lua(lua, &items, session_summary_to_lua);
  }
  Ok(values)
}

fn add_command(
  lua: &Lua,
  namespace: &Table,
  name: &str,
  executor: &SharedExecutor,
  parser: impl Fn(
    &Lua,
    &Variadic<Value>,
    &SharedExecutor,
  ) -> LuaResult<(HeadlessRequest, Option<Function>)>
  + 'static,
) -> LuaResult<()> {
  let executor = Rc::clone(executor);
  let lua = lua.clone();
  namespace.set(
    name,
    lua.create_function(move |lua, values: Variadic<Value>| {
      let (request, callback) = parser(lua, &values, &executor)?;
      run_request(lua, &executor, request, callback)
    })?,
  )?;
  Ok(())
}

fn add_list<T>(
  lua: &Lua,
  namespace: &Table,
  name: &str,
  executor: &SharedExecutor,
  parser: impl Fn(&Lua, &Variadic<Value>) -> LuaResult<HeadlessRequest> + 'static,
  convert: fn(&Lua, &T) -> LuaResult<Table>,
  expected: fn(HeadlessResult) -> Option<Vec<T>>,
) -> LuaResult<()>
where
  T: Clone + 'static,
{
  let executor = Rc::clone(executor);
  namespace.set(
    name,
    lua.create_function(move |lua, values: Variadic<Value>| {
      let request = parser(lua, &values)?;
      run_list(&executor, request, convert, expected)
    })?,
  )?;
  Ok(())
}

fn register_commands(
  lua: &Lua,
  session: &Table,
  workspace: &Table,
  tab: &Table,
  server: &Table,
  executor: &SharedExecutor,
) -> LuaResult<()> {
  add_list(
    lua,
    session,
    "list",
    executor,
    |_, _| Ok(HeadlessRequest::SessionList),
    session_summary_to_lua,
    |result| match result {
      HeadlessResult::Sessions(items) => Some(items),
      _ => None,
    },
  )?;

  add_command(lua, session, "create", executor, |lua, values, _| {
    let options = options(lua, values)?;
    Ok((
      HeadlessRequest::SessionCreate {
        name: option_string(&options, "name")?,
        workspace_name: option_string(&options, "workspace_name")?,
      },
      option_callback(&options)?,
    ))
  })?;
  add_command(lua, session, "update", executor, |lua, values, _| {
    let options = options(lua, values)?;
    Ok((
      HeadlessRequest::SessionRename {
        id: Some(required_string(&options, "id")?),
        name: required_string(&options, "name")?,
      },
      None,
    ))
  })?;
  add_command(lua, session, "remove", executor, |lua, values, _| {
    let options = options(lua, values)?;
    Ok((
      HeadlessRequest::SessionRemove {
        id: Some(required_string(&options, "id")?),
      },
      None,
    ))
  })?;
  add_command(lua, session, "focus", executor, |lua, values, executor| {
    let options = options(lua, values)?;
    let id = match (option_string(&options, "id")?, option_string(&options, "name")?) {
      (Some(id), None) => id,
      (None, Some(name)) => {
        let sessions = executor
          .borrow_mut()
          .execute(HeadlessRequest::SessionList)
          .map_err(mlua::Error::external)?;
        let HeadlessResult::Sessions(sessions) = sessions else {
          return Err(mlua::Error::external("unexpected Session list response"));
        };
        sessions
          .into_iter()
          .find(|session| session.name == name)
          .map(|session| session.id)
          .ok_or_else(|| mlua::Error::external(format!("Session {name} does not exist")))?
      }
      _ => return Err(mlua::Error::external("focus requires exactly one of id or name")),
    };
    Ok((HeadlessRequest::SessionFocus { id: Some(id) }, None))
  })?;

  add_list(
    lua,
    workspace,
    "list",
    executor,
    |lua, values| {
      let options = options(lua, values)?;
      Ok(HeadlessRequest::WorkspaceList {
        session_id: Some(required_string(&options, "session")?),
      })
    },
    workspace_summary_to_lua,
    |result| match result {
      HeadlessResult::Workspaces(items) => Some(items),
      _ => None,
    },
  )?;
  add_command(lua, workspace, "create", executor, |lua, values, _| {
    let options = options(lua, values)?;
    Ok((
      HeadlessRequest::WorkspaceCreate {
        session_id: Some(required_string(&options, "session")?),
        name: option_string(&options, "name")?,
        working_directory: PathBuf::from(required_string(&options, "working_directory")?),
        focus: option_bool(&options, "focus")?,
      },
      option_callback(&options)?,
    ))
  })?;
  {
    let executor = Rc::clone(executor);
    workspace.set(
      "update",
      lua.create_function(move |lua, values: Variadic<Value>| {
        let options = options(lua, &values)?;
        let id = Some(required_string(&options, "id")?);
        let name = option_string(&options, "name")?;
        let directory = option_string(&options, "working_directory")?;
        if name.is_none() && directory.is_none() {
          return Err(mlua::Error::external("cmd.workspace.update requires a field"));
        }
        if let Some(name) = name {
          run_request(
            lua,
            &executor,
            HeadlessRequest::WorkspaceRename {
              id: id.clone(),
              name,
            },
            None,
          )?;
        }
        if let Some(working_directory) = directory {
          run_request(
            lua,
            &executor,
            HeadlessRequest::WorkspaceSetCwd {
              id,
              working_directory: PathBuf::from(working_directory),
            },
            None,
          )?;
        }
        Ok(())
      })?,
    )?;
  }
  add_command(lua, workspace, "remove", executor, |lua, values, _| {
    let options = options(lua, values)?;
    Ok((
      HeadlessRequest::WorkspaceRemove {
        id: Some(required_string(&options, "id")?),
      },
      None,
    ))
  })?;
  add_command(lua, workspace, "focus", executor, |lua, values, _| {
    let options = options(lua, values)?;
    Ok((
      HeadlessRequest::WorkspaceFocus {
        id: Some(required_string(&options, "id")?),
      },
      None,
    ))
  })?;
  add_command(lua, workspace, "last", executor, |lua, values, _| {
    let options = options(lua, values)?;
    Ok((
      HeadlessRequest::WorkspaceLast {
        session_id: Some(required_string(&options, "session")?),
      },
      None,
    ))
  })?;

  add_list(
    lua,
    tab,
    "list",
    executor,
    |lua, values| {
      let options = options(lua, values)?;
      Ok(HeadlessRequest::TabList {
        workspace_id: Some(required_string(&options, "workspace")?),
      })
    },
    tab_summary_to_lua,
    |result| match result {
      HeadlessResult::Tabs(items) => Some(items),
      _ => None,
    },
  )?;
  add_command(lua, tab, "create", executor, |lua, values, _| {
    let options = options(lua, values)?;
    Ok((
      HeadlessRequest::TabCreate {
        workspace_id: Some(required_string(&options, "workspace")?),
        name: option_string(&options, "name")?,
        command: option_string_array(&options, "command")?,
        focus: option_bool(&options, "focus")?,
      },
      option_callback(&options)?,
    ))
  })?;
  {
    let executor = Rc::clone(executor);
    tab.set(
      "update",
      lua.create_function(move |lua, values: Variadic<Value>| {
        let options = options(lua, &values)?;
        let id = Some(required_string(&options, "id")?);
        let mut changed = false;
        if options.contains_key("name")? {
          run_request(
            lua,
            &executor,
            HeadlessRequest::TabRename {
              id: id.clone(),
              name: option_string(&options, "name")?,
            },
            None,
          )?;
          changed = true;
        }
        if let Some(index) = options.get::<Option<i64>>("index")? {
          run_request(lua, &executor, HeadlessRequest::TabMove { id, index }, None)?;
          changed = true;
        }
        if changed {
          Ok(())
        } else {
          Err(mlua::Error::external("cmd.tab.update requires a field"))
        }
      })?,
    )?;
  }
  add_command(lua, tab, "send", executor, |lua, values, _| {
    let options = options(lua, values)?;
    Ok((
      HeadlessRequest::TabSend {
        id: Some(required_string(&options, "id")?),
        text: required_string(&options, "text")?,
        submit: option_bool(&options, "submit")?,
      },
      None,
    ))
  })?;
  add_command(lua, tab, "send_key", executor, |lua, values, _| {
    let options = options(lua, values)?;
    let keys = option_string_array(&options, "keys")?
      .ok_or_else(|| mlua::Error::external("cmd.tab.send_key requires 'keys'"))?;
    Ok((
      HeadlessRequest::TabSendKey {
        id: Some(required_string(&options, "id")?),
        keys,
      },
      None,
    ))
  })?;
  {
    let executor = Rc::clone(executor);
    tab.set(
      "capture",
      lua.create_function(move |lua, values: Variadic<Value>| {
        let options = options(lua, &values)?;
        let result = executor
          .borrow_mut()
          .execute(HeadlessRequest::TabCapture {
            id: Some(required_string(&options, "id")?),
            trim: option_bool(&options, "trim")?,
            unwrap: option_bool(&options, "unwrap")?,
          })
          .map_err(mlua::Error::external)?;
        let HeadlessResult::Captured(capture) = result else {
          return Err(mlua::Error::external("unexpected capture response"));
        };
        let table = lua.create_table()?;
        table.set("text", capture.text.as_str())?;
        table.set("rows", capture.rows)?;
        table.set("columns", capture.columns)?;
        table.set("exit_code", capture.exit_code)?;
        Ok(table)
      })?,
    )?;
  }
  {
    let executor = Rc::clone(executor);
    tab.set(
      "wait",
      lua.create_function(move |lua, values: Variadic<Value>| {
        let options = options(lua, &values)?;
        let workspace_id = required_string(&options, "workspace")?;
        let tab_id = required_string(&options, "id")?;
        let timeout_ms = options.get::<Option<u64>>("timeout_ms")?;
        let exit_code = wait_for_tab_exit(&executor, &workspace_id, &tab_id, timeout_ms)
          .map_err(mlua::Error::external)?;
        let table = lua.create_table()?;
        table.set("exit_code", exit_code)?;
        Ok(table)
      })?,
    )?;
  }
  add_command(lua, tab, "remove", executor, |lua, values, _| {
    let options = options(lua, values)?;
    Ok((
      HeadlessRequest::TabRemove {
        id: Some(required_string(&options, "id")?),
      },
      None,
    ))
  })?;
  add_command(lua, tab, "focus", executor, |lua, values, _| {
    let options = options(lua, values)?;
    Ok((
      HeadlessRequest::TabFocus {
        id: option_string(&options, "id")?,
        index: options.get::<Option<usize>>("index")?,
        workspace_id: option_string(&options, "workspace")?,
      },
      None,
    ))
  })?;
  add_command(lua, tab, "last", executor, |lua, values, _| {
    let options = options(lua, values)?;
    Ok((
      HeadlessRequest::TabLast {
        workspace_id: Some(required_string(&options, "workspace")?),
      },
      None,
    ))
  })?;

  add_command(lua, server, "stop", executor, |_, _, _| Ok((HeadlessRequest::StopServer, None)))?;
  Ok(())
}

pub fn run(
  endpoint: Endpoint,
  script: ScriptInput,
  arguments: &[String],
  working_directory: PathBuf,
) -> Result<(), Box<dyn std::error::Error>> {
  let (source, chunk_name) = match script {
    ScriptInput::File(path) => {
      (std::fs::read_to_string(&path)?, path.to_string_lossy().into_owned())
    }
    ScriptInput::Source(source) => (source, "=(command line)".to_owned()),
  };
  let lua = Lua::new();
  let cmd = lua.create_table()?;
  let session = lua.create_table()?;
  let workspace = lua.create_table()?;
  let tab = lua.create_table()?;
  let server = lua.create_table()?;
  cmd.set("session", session.clone())?;
  cmd.set("workspace", workspace.clone())?;
  cmd.set("tab", tab.clone())?;
  cmd.set("server", server.clone())?;
  lua.globals().set("cmd", cmd)?;
  let args = lua.create_table_with_capacity(arguments.len(), 0)?;
  for (index, argument) in arguments.iter().enumerate() {
    args.set(index + 1, argument.as_str())?;
  }
  lua.globals().set("args", args)?;
  let g = lua.create_table()?;
  g.set("session", Value::Nil)?;
  g.set("active_workspace", Value::Nil)?;
  g.set("active_tab", Value::Nil)?;
  g.set("last_error", Value::Nil)?;
  g.set("mode", "headless")?;
  lua.globals().set("g", g.clone())?;
  lua.globals().set("global", g.clone())?;

  let mut stream = transport::connect(&endpoint)?;
  write_frame(
    &mut stream,
    &ClientMessage::HeadlessHello(HeadlessHello {
      protocol_version: PROTOCOL_VERSION,
      working_directory,
      shell: crate::shell::fallback_shell(),
      environment: std::env::vars_os().collect(),
    }),
  )?;
  let executor = Rc::new(RefCell::new(Executor {
    stream,
    lua: lua.clone(),
    g: g.clone(),
    next_id: 1,
    connection_open: true,
    failed: false,
  }));
  register_commands(&lua, &session, &workspace, &tab, &server, &executor)?;
  if let Err(error) = lua.load(source).set_name(chunk_name).exec() {
    log_script_error(&error.to_string());
    eprintln!("zmux run: {error}");
    g.set("last_error", error.to_string())?;
    executor.borrow_mut().failed = true;
  }
  if executor.borrow().failed {
    Err(io::Error::other("headless script failed").into())
  } else {
    Ok(())
  }
}
