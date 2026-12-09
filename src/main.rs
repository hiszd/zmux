mod client;
mod clipboard;
mod events;
mod headless;
mod input;
mod lua;
mod pane;
mod platform;
mod server;
mod shell;
mod skill;
mod terminal_emulator;
mod trace;
mod ui;

use std::{
  fs,
  io::{
    self,
    IsTerminal,
    Write,
  },
  path::{
    Path,
    PathBuf,
  },
  process::{
    Command as ProcessCommand,
    Stdio,
  },
  thread,
  time::Duration,
};

use trace::Trace;
use zmux::{
  protocol::{
    AdminRequest,
    AdminResponse,
    ClientMessage,
    HeadlessRequest,
    HeadlessResult,
    ServerMessage,
    Viewport,
    read_frame,
    write_frame,
  },
  transport::{
    self,
    Endpoint,
  },
};

enum Command {
  New {
    session_name: Option<String>,
    strict: bool,
    path: Option<PathBuf>,
  },
  Attach(String),
  List {
    attach: bool,
    query: Option<String>,
    json: bool,
  },
  WorkspaceList(String),
  WorkspaceLast(String),
  TabLast(String),
  TabList {
    workspace: String,
    json: bool,
  },
  TabCreate {
    workspace: String,
    name: Option<String>,
    command: Option<Vec<String>>,
    focus: bool,
    json: bool,
  },
  TabCapture {
    tab: String,
    trim: bool,
    unwrap: bool,
    json: bool,
  },
  TabSend {
    tab: String,
    text: String,
    submit: bool,
  },
  TabSendKey {
    tab: String,
    keys: Vec<String>,
  },
  TabWait {
    tab: String,
    timeout_ms: Option<u64>,
  },
  TabRemove {
    tab: String,
  },
  Skill {
    action: String,
    agents: Vec<String>,
    project: bool,
    dry_run: bool,
    force: bool,
    json: bool,
  },
  Kill(String),
  ServerStop,
  ServerStatus,
  Run {
    source: headless::ScriptInput,
    path: Option<PathBuf>,
    arguments: Vec<String>,
  },
  Keybinds {
    json: bool,
  },
  Config(ConfigCommand),
}

#[derive(Clone, Copy)]
enum ConfigCommand {
  Init { replace: bool },
  Check,
}

struct CliOptions {
  command: Command,
  socket_instance: String,
  server_process: bool,
}

#[derive(Clone, Copy)]
enum ConfigPlatform {
  #[cfg(any(test, all(unix, not(target_os = "macos"))))]
  Unix,
  #[cfg(any(test, target_os = "macos"))]
  MacOs,
  #[cfg(any(test, target_os = "windows"))]
  Windows,
  #[cfg(any(test, not(any(unix, target_os = "windows"))))]
  Other,
}

fn config_path_for(
  platform: ConfigPlatform,
  _xdg_config_home: Option<&std::path::Path>,
  home: Option<&std::path::Path>,
  _appdata: Option<&std::path::Path>,
) -> Option<PathBuf> {
  let config_directory = match platform {
    #[cfg(any(test, all(unix, not(target_os = "macos"))))]
    ConfigPlatform::Unix => _xdg_config_home
      .filter(|path| path.is_absolute())
      .map(PathBuf::from)
      .or_else(|| home.map(|path| path.join(".config")))?,
    #[cfg(any(test, target_os = "macos"))]
    ConfigPlatform::MacOs => home?.join("Library/Application Support"),
    #[cfg(any(test, target_os = "windows"))]
    ConfigPlatform::Windows => _appdata
      .map(PathBuf::from)
      .or_else(|| home.map(|path| path.join("AppData/Roaming")))?,
    #[cfg(any(test, not(any(unix, target_os = "windows"))))]
    ConfigPlatform::Other => home?.join(".config"),
  };
  Some(config_directory.join("zmux").join("zmux.lua"))
}

fn data_directory_for(
  platform: ConfigPlatform,
  xdg_data_home: Option<&std::path::Path>,
  home: Option<&std::path::Path>,
  _local_app_data: Option<&std::path::Path>,
) -> Option<PathBuf> {
  let data_directory = match platform {
    #[cfg(any(test, all(unix, not(target_os = "macos"))))]
    ConfigPlatform::Unix => xdg_data_home
      .filter(|path| path.is_absolute())
      .map(PathBuf::from)
      .or_else(|| home.map(|path| path.join(".local/share")))?,
    #[cfg(any(test, target_os = "macos"))]
    ConfigPlatform::MacOs => home?.join("Library/Application Support"),
    #[cfg(any(test, target_os = "windows"))]
    ConfigPlatform::Windows => _local_app_data
      .map(PathBuf::from)
      .or_else(|| home.map(|path| path.join("AppData/Local")))?,
    #[cfg(any(test, not(any(unix, target_os = "windows"))))]
    ConfigPlatform::Other => home?.join(".local/share"),
  };
  Some(data_directory.join("zmux"))
}

fn default_data_directory() -> Option<PathBuf> {
  let home = std::env::var_os("HOME")
    .or_else(|| std::env::var_os("USERPROFILE"))
    .map(PathBuf::from);
  let xdg_data_home = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from);
  let local_app_data = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
  #[cfg(target_os = "windows")]
  let platform = ConfigPlatform::Windows;
  #[cfg(target_os = "macos")]
  let platform = ConfigPlatform::MacOs;
  #[cfg(all(unix, not(target_os = "macos")))]
  let platform = ConfigPlatform::Unix;
  #[cfg(not(any(unix, target_os = "windows")))]
  let platform = ConfigPlatform::Other;
  data_directory_for(platform, xdg_data_home.as_deref(), home.as_deref(), local_app_data.as_deref())
}

fn resolve_config_path(explicit: Option<PathBuf>, default: Option<PathBuf>) -> Option<PathBuf> {
  explicit.or(default)
}

fn default_config_path() -> Option<PathBuf> {
  let home = std::env::var_os("HOME")
    .or_else(|| std::env::var_os("USERPROFILE"))
    .map(PathBuf::from);
  let xdg_config_home = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
  let appdata = std::env::var_os("APPDATA").map(PathBuf::from);
  #[cfg(target_os = "windows")]
  let platform = ConfigPlatform::Windows;
  #[cfg(target_os = "macos")]
  let platform = ConfigPlatform::MacOs;
  #[cfg(all(unix, not(target_os = "macos")))]
  let platform = ConfigPlatform::Unix;
  #[cfg(not(any(unix, target_os = "windows")))]
  let platform = ConfigPlatform::Other;
  config_path_for(platform, xdg_config_home.as_deref(), home.as_deref(), appdata.as_deref())
}

fn main() {
  let log_guards = match Trace::init_from_environment() {
    Ok(guards) => guards,
    Err(error) => {
      eprintln!("Could not initialize application log: {error}");
      std::process::exit(1);
    }
  };
  let trace = Trace::from_environment();
  trace.operation("application", "started");
  if let Err(error) = run() {
    trace.error("application", error.as_ref());
    eprintln!("Error: {error}");
    drop(log_guards);
    std::process::exit(1);
  }
  trace.operation("application", "stopped normally");
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
  let arguments: Vec<String> = std::env::args().skip(1).collect();
  let options = parse_args(arguments.clone().into_iter())?;
  if options.server_process {
    return server::run(Endpoint::try_new(Some(&options.socket_instance))?);
  }
  if let Command::Keybinds { json } = &options.command {
    let config = keybinds_configuration(&arguments)?;
    return print_keybinds(&config, *json);
  }
  if let Command::Config(command) = &options.command {
    return run_config_command(*command, &arguments);
  }
  if let Some(data_directory) = default_data_directory() {
    if let Err(error) = fs::create_dir_all(&data_directory) {
      tracing::error!(
        target: "zmux::operation",
        context = "lua_ls.data_directory",
        path = %data_directory.display(),
        error = ?error,
        "could not create LuaLS data directory"
      );
      eprintln!("Could not create LuaLS data directory {}: {error}", data_directory.display());
    }
    if let Some(config_path) = default_config_path() {
      if let Some(config_directory) = config_path.parent() {
        if let Err(error) = migrate_legacy_definitions(config_directory, &data_directory) {
          tracing::error!(
            target: "zmux::operation",
            context = "lua_ls.migrate_definitions",
            error = ?error,
            "could not migrate LuaLS definitions"
          );
          eprintln!("Could not migrate LuaLS definitions: {error}");
        }
        if let Err(error) = sync_lua_ls_config(config_directory) {
          tracing::error!(
            target: "zmux::operation",
            context = "lua_ls.sync_config",
            path = %config_directory.display(),
            error = ?error,
            "could not update LuaLS config"
          );
          eprintln!("Could not update LuaLS config in {}: {error}", config_directory.display());
        }
      }
    }
    if let Err(error) = sync_lua_ls_data_files(&data_directory) {
      tracing::error!(
        target: "zmux::operation",
        context = "lua_ls.sync_data_files",
        path = %data_directory.display(),
        error = ?error,
        "could not update LuaLS support files"
      );
      eprintln!("Could not update LuaLS support files in {}: {error}", data_directory.display());
    }
  }
  let endpoint = Endpoint::try_new(Some(&options.socket_instance))?;

  match options.command {
    Command::New {
      session_name,
      strict,
      path,
    } => launch_client(&endpoint, &arguments, lua::LaunchState {
      command: "new".to_owned(),
      session_name,
      create_if_missing: true,
      fail_if_exists: strict,
      require_session: false,
      picker_query: None,
      working_directory: path.unwrap_or(std::env::current_dir()?),
    }),
    Command::Attach(session_name) => launch_client(&endpoint, &arguments, lua::LaunchState {
      command: "attach".to_owned(),
      session_name: Some(session_name),
      create_if_missing: false,
      fail_if_exists: false,
      require_session: true,
      picker_query: None,
      working_directory: std::env::current_dir()?,
    }),
    Command::TabList { workspace, json } => {
      ensure_server(&endpoint)?;
      let tabs = headless::list_tabs(&endpoint, workspace)?;
      if json {
        println!("{}", serde_json::to_string_pretty(&tabs).expect("serialize Tabs"));
      } else if tabs.is_empty() {
        println!("no tabs");
      } else {
        println!("ACTIVE  TAB     NAME        PROCESS     EXIT");
        for tab in tabs {
          println!(
            "{:<7} {:<8} {:<12} {:<10} {}",
            if tab.active { "*" } else { "" },
            tab.id,
            tab.name,
            tab.process.as_deref().unwrap_or("-"),
            tab
              .exit_code
              .map_or_else(|| "-".to_owned(), |code| code.to_string()),
          );
        }
      }
      Ok(())
    }
    Command::TabCreate {
      workspace,
      name,
      command,
      focus,
      json,
    } => {
      ensure_server(&endpoint)?;
      let id = headless::create_tab(&endpoint, workspace, name, command, focus)?;
      if json {
        println!("{{\"id\": {:?}}}", id);
      } else {
        println!("{id}");
      }
      Ok(())
    }
    Command::TabCapture {
      tab,
      trim,
      unwrap,
      json,
    } => {
      ensure_server(&endpoint)?;
      let capture = headless::capture_tab(&endpoint, tab, trim, unwrap)?;
      if json {
        println!("{}", serde_json::to_string_pretty(&capture).expect("serialize capture"));
      } else {
        println!("{}", capture.text);
      }
      Ok(())
    }
    Command::TabSend { tab, text, submit } => {
      ensure_server(&endpoint)?;
      report_last_outcome(headless::send_request(&endpoint, HeadlessRequest::TabSend {
        id: Some(tab),
        text,
        submit,
      })?)?;
      Ok(())
    }
    Command::TabSendKey { tab, keys } => {
      ensure_server(&endpoint)?;
      report_last_outcome(headless::send_request(&endpoint, HeadlessRequest::TabSendKey {
        id: Some(tab),
        keys,
      })?)?;
      Ok(())
    }
    Command::TabWait { tab, timeout_ms } => {
      ensure_server(&endpoint)?;
      // `tab wait` exits with the Tab's process status (not zmux's own
      // error codes). A timeout is a failure of the wait itself (exit 1
      // via the error path).
      let exit_code = headless::wait_for_tab(&endpoint, tab, timeout_ms)?;
      if exit_code != 0 {
        std::process::exit(exit_code as i32);
      }
      Ok(())
    }
    Command::TabRemove { tab } => {
      ensure_server(&endpoint)?;
      report_last_outcome(headless::send_request(&endpoint, HeadlessRequest::TabRemove {
        id: Some(tab),
      })?)?;
      Ok(())
    }
    Command::Skill {
      action,
      agents,
      project,
      dry_run,
      force,
      json,
    } => skill::run(skill::SkillOptions {
      action,
      agents,
      project,
      dry_run,
      force,
      json,
    }),
    Command::List {
      attach: true,
      query,
      json: _,
    } => launch_client(&endpoint, &arguments, lua::LaunchState {
      command: "list".to_owned(),
      session_name: None,
      create_if_missing: false,
      fail_if_exists: false,
      require_session: true,
      picker_query: query,
      working_directory: std::env::current_dir()?,
    }),
    Command::WorkspaceList(session_name) => {
      let workspaces = headless::list_workspaces(&endpoint, session_name)?;
      if workspaces.is_empty() {
        println!("no workspaces");
      } else {
        println!("ACTIVE  WORKSPACE             WORKING DIRECTORY");
        for workspace in workspaces {
          println!(
            "{:<6} {:<21} {}",
            if workspace.active { "*" } else { "" },
            workspace.name,
            workspace.working_directory.display()
          );
        }
      }
      Ok(())
    }
    Command::WorkspaceLast(session_id) => {
      report_last_outcome(headless::send_request(&endpoint, HeadlessRequest::WorkspaceLast {
        session_id: Some(session_id),
      })?)
    }
    Command::TabLast(workspace_id) => {
      report_last_outcome(headless::send_request(&endpoint, HeadlessRequest::TabLast {
        workspace_id: Some(workspace_id),
      })?)
    }
    Command::Run {
      source,
      path,
      arguments: script_arguments,
    } => {
      ensure_server(&endpoint)?;
      let path = path.unwrap_or(std::env::current_dir()?);
      let path = if path.is_absolute() {
        path
      } else {
        std::env::current_dir()?.join(path)
      };
      headless::run(endpoint, source, &script_arguments, path)
    }
    command => run_admin_command(endpoint, command),
  }
}

fn parse_args(arguments: impl Iterator<Item = String>) -> Result<CliOptions, io::Error> {
  let mut arguments = arguments.peekable();
  let Some(command) = arguments.next() else {
    return Err(io::Error::new(
      io::ErrorKind::InvalidInput,
      "a command is required; use 'zmux --help' to see available commands",
    ));
  };
  if command == "--_server" {
    let socket_instance = arguments
      .next()
      .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "server instance is required"))?;
    return Ok(CliOptions {
      command: Command::New {
        session_name: None,
        strict: false,
        path: None,
      },
      socket_instance,
      server_process: true,
    });
  }
  if command == "--help" || command == "-h" {
    print_help();
    std::process::exit(0);
  }

  let mut socket_instance = "default".to_owned();
  let command = match command.as_str() {
    "keybinds" => {
      let mut json = false;
      for argument in arguments.by_ref() {
        match argument.as_str() {
          "--json" => json = true,
          "--help" | "-h" => {
            print_help();
            std::process::exit(0);
          }
          other => return Err(invalid_argument(other)),
        }
      }
      Command::Keybinds { json }
    }
    "config" => {
      let subcommand = arguments.next().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "config requires init or check")
      })?;
      match subcommand.as_str() {
        "init" => {
          let mut replace = false;
          for argument in arguments {
            match argument.as_str() {
              "--replace" => replace = true,
              "--help" | "-h" => {
                print_help();
                std::process::exit(0);
              }
              other => return Err(invalid_argument(other)),
            }
          }
          Command::Config(ConfigCommand::Init { replace })
        }
        "check" => {
          if let Some(argument) = arguments.next() {
            return Err(invalid_argument(&argument));
          }
          Command::Config(ConfigCommand::Check)
        }
        "--help" | "-h" => {
          print_help();
          std::process::exit(0);
        }
        other => return Err(invalid_argument(other)),
      }
    }
    "run" => {
      let mut path = None;
      let mut source = None;
      let mut script_arguments = Vec::new();
      while let Some(argument) = arguments.next() {
        if source.is_some() {
          script_arguments.push(argument);
          continue;
        }
        match argument.as_str() {
          "--help" | "-h" => {
            print_run_help();
            std::process::exit(0);
          }
          "--path" => {
            path = Some(
              arguments
                .next()
                .ok_or_else(|| {
                  io::Error::new(io::ErrorKind::InvalidInput, "--path requires a path")
                })?
                .into(),
            )
          }
          "--socket" => {
            socket_instance = arguments.next().ok_or_else(|| {
              io::Error::new(io::ErrorKind::InvalidInput, "--socket requires a name")
            })?
          }
          "--string" => {
            let value = arguments.next().ok_or_else(|| {
              io::Error::new(io::ErrorKind::InvalidInput, "--string requires Lua source")
            })?;
            source = Some(headless::ScriptInput::Source(value));
          }
          value if !value.starts_with('-') => {
            source = Some(headless::ScriptInput::File(value.into()))
          }
          other => return Err(invalid_argument(other)),
        }
      }
      Command::Run {
        source: source.ok_or_else(|| {
          io::Error::new(io::ErrorKind::InvalidInput, "run requires --string SOURCE or a Lua file")
        })?,
        path,
        arguments: script_arguments,
      }
    }
    "new" => {
      let mut session_name = None;
      let mut strict = false;
      let mut path = None;
      while let Some(argument) = arguments.next() {
        match argument.as_str() {
          "--strict" => strict = true,
          "--path" => {
            path = Some(
              arguments
                .next()
                .ok_or_else(|| {
                  io::Error::new(io::ErrorKind::InvalidInput, "--path requires a path")
                })?
                .into(),
            );
          }
          "--socket" => {
            socket_instance = arguments.next().ok_or_else(|| {
              io::Error::new(io::ErrorKind::InvalidInput, "--socket requires a name")
            })?;
          }
          "--help" | "-h" => {
            print_help();
            std::process::exit(0);
          }
          other if !other.starts_with('-') && session_name.is_none() => {
            session_name = Some(parse_session_name(other)?);
          }
          other => return Err(invalid_argument(other)),
        }
      }
      Command::New {
        session_name,
        strict,
        path,
      }
    }
    "attach" => {
      let value = arguments.next().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "attach requires a session name")
      })?;
      let session_name = parse_session_name(&value)?;
      while let Some(argument) = arguments.next() {
        match argument.as_str() {
          "--socket" => {
            socket_instance = arguments.next().ok_or_else(|| {
              io::Error::new(io::ErrorKind::InvalidInput, "--socket requires a name")
            })?;
          }
          "--help" | "-h" => {
            print_help();
            std::process::exit(0);
          }
          other => return Err(invalid_argument(other)),
        }
      }
      Command::Attach(session_name)
    }
    "list" => {
      let mut attach = false;
      let mut query = None;
      let mut json = false;
      while let Some(argument) = arguments.next() {
        if let Some(value) = argument
          .strip_prefix("--attach=")
          .or_else(|| argument.strip_prefix("-a="))
        {
          attach = true;
          query = sanitize_picker_query(value);
          continue;
        }
        match argument.as_str() {
          "--json" => json = true,
          "--attach" | "-a" => {
            attach = true;
            query = None;
            if let Some(next) = arguments.peek() {
              if !is_list_option(next) {
                let value = arguments.next().expect("peeked query is present");
                if value.starts_with('-') {
                  return Err(invalid_argument(&value));
                }
                query = sanitize_picker_query(&value);
              }
            }
          }
          "--socket" => {
            socket_instance = arguments.next().ok_or_else(|| {
              io::Error::new(io::ErrorKind::InvalidInput, "--socket requires a name")
            })?;
          }
          "--help" | "-h" => {
            print_help();
            std::process::exit(0);
          }
          other if attach => {
            let _ = other;
          }
          other => return Err(invalid_argument(other)),
        }
      }
      Command::List {
        attach,
        query,
        json,
      }
    }
    "workspace" => {
      let subcommand = arguments
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "workspace requires list"))?;
      match subcommand.as_str() {
        "list" => {
          let session = arguments.next().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "workspace list requires a session name")
          })?;
          let session = parse_session_name(&session)?;
          while let Some(argument) = arguments.next() {
            match argument.as_str() {
              "--socket" => {
                socket_instance = arguments.next().ok_or_else(|| {
                  io::Error::new(io::ErrorKind::InvalidInput, "--socket requires a name")
                })?;
              }
              "--help" | "-h" => {
                print_help();
                std::process::exit(0);
              }
              other => return Err(invalid_argument(other)),
            }
          }
          Command::WorkspaceList(session)
        }
        "last" => {
          let value = arguments.next().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "workspace last requires a session name")
          })?;
          let session = parse_session_name(&value)?;
          reject_command_arguments(&mut arguments, "workspace last", &mut socket_instance)?;
          Command::WorkspaceLast(session)
        }
        "--help" | "-h" => {
          print_help();
          std::process::exit(0);
        }
        other => return Err(invalid_argument(other)),
      }
    }
    "tab" => {
      let subcommand = arguments.next().ok_or_else(|| {
        io::Error::new(
          io::ErrorKind::InvalidInput,
          "tab requires last, list, create, capture, send, send-key, wait, or remove",
        )
      })?;
      match subcommand.as_str() {
        "last" => {
          let value = arguments.next().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "tab last requires a workspace ID")
          })?;
          reject_command_arguments(&mut arguments, "tab last", &mut socket_instance)?;
          Command::TabLast(value)
        }
        "list" => {
          let workspace = arguments.next().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "tab list requires a workspace ID")
          })?;
          let mut json = false;
          while let Some(argument) = arguments.next() {
            match argument.as_str() {
              "--json" => json = true,
              "--socket" => {
                socket_instance = arguments.next().ok_or_else(|| {
                  io::Error::new(io::ErrorKind::InvalidInput, "--socket requires a name")
                })?
              }
              "--help" | "-h" => {
                print_help();
                std::process::exit(0);
              }
              other => return Err(invalid_argument(other)),
            }
          }
          Command::TabList { workspace, json }
        }
        "create" => {
          let workspace = arguments.next().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "tab create requires a workspace ID")
          })?;
          let mut name = None;
          let mut json = false;
          let mut focus = false;
          let mut command: Option<Vec<String>> = None;
          while let Some(argument) = arguments.next() {
            match argument.as_str() {
              "--" => {
                let argv: Vec<String> = arguments.by_ref().collect();
                if argv.is_empty() {
                  return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "tab create requires a command after --",
                  ));
                }
                command = Some(argv);
                break;
              }
              "--name" => {
                name = Some(arguments.next().ok_or_else(|| {
                  io::Error::new(io::ErrorKind::InvalidInput, "--name requires a value")
                })?)
              }
              "--json" => json = true,
              "--focus" => focus = true,
              "--socket" => {
                socket_instance = arguments.next().ok_or_else(|| {
                  io::Error::new(io::ErrorKind::InvalidInput, "--socket requires a name")
                })?
              }
              "--help" | "-h" => {
                print_help();
                std::process::exit(0);
              }
              other => return Err(invalid_argument(other)),
            }
          }
          Command::TabCreate {
            workspace,
            name,
            command,
            focus,
            json,
          }
        }
        "capture" => {
          let tab = arguments.next().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "tab capture requires a tab ID")
          })?;
          let (mut trim, mut unwrap, mut json) = (false, false, false);
          while let Some(argument) = arguments.next() {
            match argument.as_str() {
              "--trim" => trim = true,
              "--unwrap" => unwrap = true,
              "--json" => json = true,
              "--socket" => {
                socket_instance = arguments.next().ok_or_else(|| {
                  io::Error::new(io::ErrorKind::InvalidInput, "--socket requires a name")
                })?
              }
              "--help" | "-h" => {
                print_help();
                std::process::exit(0);
              }
              other => return Err(invalid_argument(other)),
            }
          }
          Command::TabCapture {
            tab,
            trim,
            unwrap,
            json,
          }
        }
        "send" => {
          let tab = arguments.next().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "tab send requires a tab ID")
          })?;
          let mut text: Option<String> = None;
          let mut submit = false;
          while let Some(argument) = arguments.next() {
            match argument.as_str() {
              "--submit" => submit = true,
              "--socket" => {
                socket_instance = arguments.next().ok_or_else(|| {
                  io::Error::new(io::ErrorKind::InvalidInput, "--socket requires a name")
                })?
              }
              "--help" | "-h" => {
                print_help();
                std::process::exit(0);
              }
              other if text.is_none() && !other.starts_with('-') => text = Some(other.to_owned()),
              other => return Err(invalid_argument(other)),
            }
          }
          let text = text
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "tab send requires text"))?;
          Command::TabSend { tab, text, submit }
        }
        "send-key" => {
          let tab = arguments.next().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "tab send-key requires a tab ID")
          })?;
          let mut keys = Vec::new();
          while let Some(argument) = arguments.next() {
            match argument.as_str() {
              "--socket" => {
                socket_instance = arguments.next().ok_or_else(|| {
                  io::Error::new(io::ErrorKind::InvalidInput, "--socket requires a name")
                })?
              }
              "--help" | "-h" => {
                print_help();
                std::process::exit(0);
              }
              other => keys.push(other.to_owned()),
            }
          }
          if keys.is_empty() {
            return Err(io::Error::new(
              io::ErrorKind::InvalidInput,
              "tab send-key requires at least one key",
            ));
          }
          Command::TabSendKey { tab, keys }
        }
        "wait" => {
          let tab = arguments.next().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "tab wait requires a tab ID")
          })?;
          let mut timeout_ms: Option<u64> = None;
          while let Some(argument) = arguments.next() {
            match argument.as_str() {
              "--for" => {
                let value = arguments.next().ok_or_else(|| {
                  io::Error::new(io::ErrorKind::InvalidInput, "--for requires a duration")
                })?;
                timeout_ms = Some(parse_duration_ms(&value)?);
              }
              "--socket" => {
                socket_instance = arguments.next().ok_or_else(|| {
                  io::Error::new(io::ErrorKind::InvalidInput, "--socket requires a name")
                })?
              }
              "--help" | "-h" => {
                print_help();
                std::process::exit(0);
              }
              other => return Err(invalid_argument(other)),
            }
          }
          Command::TabWait { tab, timeout_ms }
        }
        "remove" => {
          let tab = arguments.next().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "tab remove requires a tab ID")
          })?;
          reject_command_arguments(&mut arguments, "tab remove", &mut socket_instance)?;
          Command::TabRemove { tab }
        }
        other => return Err(invalid_argument(other)),
      }
    }
    "skill" => {
      let action = arguments.next().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "skill requires setup, status, remove, or show")
      })?;
      let mut agents = Vec::new();
      let (mut project, mut dry_run, mut force, mut json) = (false, false, false, false);
      while let Some(argument) = arguments.next() {
        match argument.as_str() {
          "--agent" => agents.push(arguments.next().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "--agent requires a name")
          })?),
          "--project" => project = true,
          "--dry-run" => dry_run = true,
          "--force" => force = true,
          "--json" => json = true,
          "--help" | "-h" => {
            print_help();
            std::process::exit(0);
          }
          other => return Err(invalid_argument(other)),
        }
      }
      Command::Skill {
        action,
        agents,
        project,
        dry_run,
        force,
        json,
      }
    }
    "kill" => {
      let value = arguments.next().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "kill requires a session name")
      })?;
      let session_name = parse_session_name(&value)?;
      reject_command_arguments(&mut arguments, "kill", &mut socket_instance)?;
      Command::Kill(session_name)
    }
    "server" => {
      let subcommand = arguments.next().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "server requires stop or status")
      })?;
      let command = match subcommand.as_str() {
        "stop" => Command::ServerStop,
        "status" => Command::ServerStatus,
        other => return Err(invalid_argument(other)),
      };
      reject_command_arguments(&mut arguments, "server", &mut socket_instance)?;
      command
    }
    other => return Err(invalid_argument(other)),
  };
  Ok(CliOptions {
    command,
    socket_instance,
    server_process: false,
  })
}

fn reject_command_arguments(
  arguments: &mut impl Iterator<Item = String>,
  command: &str,
  socket_instance: &mut String,
) -> Result<(), io::Error> {
  while let Some(argument) = arguments.next() {
    if argument == "--socket" {
      *socket_instance = arguments
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "--socket requires a name"))?;
    } else {
      return Err(invalid_argument(argument.as_str()));
    }
  }
  let _ = command;
  Ok(())
}

fn is_list_option(argument: &str) -> bool {
  matches!(argument, "--attach" | "-a" | "--socket" | "--help" | "-h")
    || argument.starts_with("--attach=")
    || argument.starts_with("-a=")
}

fn sanitize_picker_query(value: &str) -> Option<String> {
  let query: String = value
    .chars()
    .filter(|character| !character.is_control())
    .collect();
  (!query.is_empty()).then_some(query)
}

fn parse_session_name(value: &str) -> Result<String, io::Error> {
  if value.is_empty() || value.chars().any(char::is_control) {
    return Err(io::Error::new(
      io::ErrorKind::InvalidInput,
      "session name must be non-empty and contain no control characters",
    ));
  }
  Ok(value.to_owned())
}

/// Parses a duration like `500ms`, `30s`, `10m`, or `2h` into milliseconds.
/// A bare number is seconds.
fn parse_duration_ms(value: &str) -> Result<u64, io::Error> {
  let (number, multiplier) = if let Some(number) = value.strip_suffix("ms") {
    (number, 1_u64)
  } else if let Some(number) = value.strip_suffix('s') {
    (number, 1_000)
  } else if let Some(number) = value.strip_suffix('m') {
    (number, 60_000)
  } else if let Some(number) = value.strip_suffix('h') {
    (number, 3_600_000)
  } else {
    (value, 1_000)
  };
  let number: u64 = number.parse().map_err(|_| {
    io::Error::new(io::ErrorKind::InvalidInput, format!("invalid duration: {value}"))
  })?;
  number.checked_mul(multiplier).ok_or_else(|| {
    io::Error::new(io::ErrorKind::InvalidInput, format!("duration too large: {value}"))
  })
}

fn invalid_argument(argument: &str) -> io::Error {
  io::Error::new(io::ErrorKind::InvalidInput, format!("unknown argument or command: {argument}"))
}

fn print_help() {
  println!("Usage:");
  println!("  zmux new [SESSION] [--strict] [--path PATH] [--socket NAME]");
  println!("  zmux attach SESSION [--socket NAME]");
  println!("  zmux list [--attach [QUERY] | -a [QUERY]] [--socket NAME]");
  println!("             use --attach=QUERY or -a=QUERY when QUERY starts with '-'");
  println!("  zmux workspace list SESSION [--socket NAME]");
  println!("  zmux tab list WORKSPACE [--json] [--socket NAME]");
  println!(
    "  zmux tab create WORKSPACE [--name NAME] [--focus] [-- COMMAND...] [--json] [--socket NAME]"
  );
  println!("  zmux tab capture TAB [--trim] [--unwrap] [--json] [--socket NAME]");
  println!("  zmux tab send TAB TEXT [--submit] [--socket NAME]");
  println!("  zmux tab send-key TAB KEY... [--socket NAME]");
  println!("  zmux tab wait TAB [--for DURATION] [--socket NAME]  (exits with the process status)");
  println!("  zmux tab remove TAB [--socket NAME]");
  println!(
    "  zmux skill setup|status|remove|show [--agent NAME] [--project] [--dry-run] [--force]"
  );
  println!("  zmux kill SESSION [--socket NAME]");
  println!("  zmux server stop [--socket NAME]");
  println!("  zmux server status [--socket NAME]");
  println!("  zmux keybinds [--json]");
  println!("  zmux config init [--replace]");
  println!("  zmux config check");
  println!(
    "  zmux run [--socket NAME] [--path DIRECTORY] [SCRIPT.lua | --string SOURCE] [SCRIPT_ARGS...]"
  );
  println!();
  println!("new attaches to SESSION or creates it if missing; --strict fails if SESSION exists.");
  println!("attach requires SESSION to already exist.");
  println!("list --attach prefills the Session picker with QUERY; the last flag wins.");
  println!(
    "tab last WORKSPACE focuses the previously focused Tab in a Workspace (session:workspace)."
  );
  println!("workspace last SESSION focuses the previously focused Workspace in a Session.");
  println!("run accepts a positional Lua file or inline source with --string.");
  println!("keybinds lists the configured key sequences; --json emits pretty JSON.");
  println!(
    "config init installs LuaLS definitions and libraries in the data directory, plus editor config and, if no zmux.lua exists yet, an example config."
  );
  println!("config check validates the effective Lua config without starting the Server.");
}

const RUN_HELP: &str = r#"zmux run - run Lua against a Server without a TUI.

Usage:
  zmux run [--socket NAME] [--path DIRECTORY] SCRIPT.lua [SCRIPT_ARGS...]
  zmux run [--socket NAME] [--path DIRECTORY] --string SOURCE [SCRIPT_ARGS...]

Options before the script source:
  --socket NAME       Server instance to use. Default: default.
  --path DIRECTORY    Launch directory for Sessions/Workspaces created by the script.
  --string SOURCE     Run inline Lua instead of reading a file.
  -h, --help          Show this help.

A Server is started if one is not already running. No TUI is started and
zmux.lua is not loaded. The script runs in a clean Lua environment; use the
globals below and print from Lua for script output.

Arguments after the source are passed to the script, even when they look like
options:

  zmux run setup.lua project main
  -- args[1] == "project", args[2] == "main"

SCRIPT.lua is resolved from the process working directory, not from --path.
--path is the launch directory used when the script creates a Session or a
Workspace.

Globals:
  args          1-based table of strings after the source
  cmd           Server-owned commands listed below
  g             state table; global is an alias for g
  g.mode        always "headless"
  g.last_error  nil until a Lua or Server command error occurs

g.session, g.active_workspace, and g.active_tab start as nil. There is no
implicit active target. Commands that need a target must receive an explicit
stable decimal-string id from list or from a create callback.

Unavailable in run scripts: opt, launch, cmd.key, cmd.event, UI constructors,
config hooks, and TUI-only verbs such as cmd.session.last.

Command grammar:
  - Each command takes one Lua options table; list commands take their parent
    id in that table, except cmd.session.list(), which takes none.
  - session/workspace keys are parent ids, never names.
  - create commands may take callback = function(id) ... end. The callback runs
    after the Server accepts the command.
  - Commands are synchronous Server requests. list returns a plain 1-based
    table directly; other verbs return no value unless they have a callback.

List results:
  cmd.session.list()          { id, name, workspace_count, tab_count }
  cmd.workspace.list{...}     { id, name, working_directory, selected }
  cmd.tab.list{...}           { id, name?, process?, directory?, exit_code?, selected }

Commands:
  Session
    cmd.session.list()
    cmd.session.create{ name = "review", workspace_name = "main", callback = fn }
    cmd.session.update{ id = "7", name = "renamed" }
    cmd.session.remove{ id = "7" }
    cmd.session.focus{ id = "7" } or cmd.session.focus{ name = "review" }

  Workspace
    cmd.workspace.list{ session = "7" }
    cmd.workspace.create{ session = "7", name = "docs",
                          working_directory = "/work/docs", callback = fn }
    cmd.workspace.update{ id = "12", name = "notes", working_directory = "/work/notes" }
    cmd.workspace.remove{ id = "12" }
    cmd.workspace.focus{ id = "12" }
    cmd.workspace.last{ session = "7" }

  Tab
    cmd.tab.list{ workspace = "12" }
    cmd.tab.create{ workspace = "12", name = "build", callback = fn }
    cmd.tab.create{ workspace = "12", command = { "make", "test" }, callback = fn }
    cmd.tab.update{ id = "22", name = "build", index = 2 }
    cmd.tab.remove{ id = "22" }
    cmd.tab.focus{ id = "22" } or cmd.tab.focus{ index = 2, workspace = "12" }
    cmd.tab.last{ workspace = "12" }
    cmd.tab.send{ id = "22", text = "cargo test\n" }
    cmd.tab.send{ id = "22", text = "cargo test", submit = true }
    cmd.tab.send_key{ id = "22", keys = { "enter" } }
    cmd.tab.capture{ id = "22", trim = true, unwrap = false }
    cmd.tab.wait{ id = "22", workspace = "12", timeout_ms = 30000 }

  Server
    cmd.server.stop()

Names cannot contain ":". Omitted optional update fields stay unchanged;
name = "" clears a custom name. cmd.session.update requires both id and name.
Tab and Workspace creation is background by default (focus is unchanged);
pass focus = true to make the created Tab/Workspace active.

Example:
  -- setup.lua
  local session_id

  cmd.session.create({
      name = "review",
      workspace_name = "main",
      callback = function(id) session_id = id end,
  })

  local workspace_id
  cmd.workspace.create({
      session = session_id,
      name = "docs",
      working_directory = "/work/docs",
      callback = function(id) workspace_id = id end,
  })
  cmd.tab.create({ workspace = workspace_id, name = "build" })

  for _, workspace in ipairs(cmd.workspace.list({ session = session_id })) do
      print(workspace.id, workspace.name, workspace.working_directory)
  end

Inline example:
  zmux run --string 'local s = cmd.session.list(); print(#s)'

A failed Lua script or Server command prints "zmux run: <error>" to stderr and
exits nonzero. See docs/guides/headless-scripting.md for the full guide.
"#;

fn print_run_help() {
  print!("{}", RUN_HELP);
}

/// Prints the warning for a last-focus request that changed nothing; the command still succeeds.
fn report_last_outcome(result: HeadlessResult) -> Result<(), Box<dyn std::error::Error>> {
  if let HeadlessResult::Warning(message) = result {
    println!("{message}");
  }
  Ok(())
}

fn run_admin_command(
  endpoint: Endpoint,
  command: Command,
) -> Result<(), Box<dyn std::error::Error>> {
  let is_status = matches!(&command, Command::ServerStatus);
  let sessions_json = matches!(&command, Command::List { json: true, .. });
  let request = match command {
    Command::List { .. } => AdminRequest::ListSessions,
    Command::Kill(name) => AdminRequest::KillSession(name),
    Command::ServerStop => AdminRequest::StopServer,
    Command::ServerStatus => AdminRequest::Status,
    Command::New { .. }
    | Command::Attach(_)
    | Command::WorkspaceList(_)
    | Command::WorkspaceLast(_)
    | Command::TabLast(_)
    | Command::TabList { .. }
    | Command::TabCreate { .. }
    | Command::TabCapture { .. }
    | Command::TabSend { .. }
    | Command::TabSendKey { .. }
    | Command::TabWait { .. }
    | Command::TabRemove { .. }
    | Command::Skill { .. }
    | Command::Run { .. }
    | Command::Keybinds { .. }
    | Command::Config(_) => unreachable!(),
  };
  let mut stream = match transport::connect(&endpoint) {
    Ok(stream) => stream,
    Err(_error) if is_status => {
      println!("stopped");
      return Ok(());
    }
    Err(error) => {
      return Err(
        format!("could not connect to server for '{}': {error}", endpoint.instance()).into(),
      );
    }
  };
  write_frame(&mut stream, &ClientMessage::Admin(request))?;
  let ServerMessage::AdminResult { result } = read_frame(&mut stream)? else {
    return Err("server returned an unexpected administrative response".into());
  };
  match result? {
    AdminResponse::Sessions(sessions) => {
      if sessions_json {
        println!("{}", serde_json::to_string_pretty(&sessions).expect("serialize Sessions"));
      } else if sessions.is_empty() {
        println!("no sessions");
      } else {
        println!("SESSION  CLIENTS  WORKSPACES  TABS");
        for session in sessions {
          println!(
            "{:<16} {:<8} {:<10} {}",
            session.number, session.clients, session.workspaces, session.tabs
          );
        }
      }
    }
    AdminResponse::Status { running, sessions } => {
      println!("{} ({} sessions)", if running { "running" } else { "stopped" }, sessions);
    }
    AdminResponse::Success => println!("ok"),
    AdminResponse::SessionReady { .. } => {
      return Err("server returned a session-preparation response to an admin command".into());
    }
  }
  Ok(())
}

fn ensure_server(endpoint: &Endpoint) -> Result<(), Box<dyn std::error::Error>> {
  if let Ok(stream) = transport::connect(endpoint) {
    drop(stream);
    return Ok(());
  }

  let executable = std::env::current_exe()?;
  let mut command = ProcessCommand::new(executable);
  command
    .arg("--_server")
    .arg(endpoint.instance())
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
  #[cfg(unix)]
  {
    use std::os::unix::process::CommandExt;
    command.process_group(0);
  }
  #[cfg(windows)]
  {
    use std::os::windows::process::CommandExt;
    command.creation_flags(0x00000008 | 0x08000000);
  }
  let _child = command.spawn()?;

  // Cold starts (notably a Windows server under ConPTY-less detach) can
  // take noticeably longer than the old 2.5s budget; poll for up to ~10s.
  let mut last_error = None;
  for attempt in 0..200 {
    match transport::connect(endpoint) {
      Ok(stream) => {
        drop(stream);
        return Ok(());
      }
      Err(error) => last_error = Some(error),
    }
    thread::sleep(Duration::from_millis(if attempt < 40 { 25 } else { 100 }));
  }
  Err(
    last_error
      .map(|error| Box::new(error) as Box<dyn std::error::Error>)
      .unwrap_or_else(|| "background Server did not start".into()),
  )
}

struct LoadedConfiguration {
  config: lua::AppConfig,
  source: Option<PathBuf>,
  watch_path: Option<PathBuf>,
}

fn launch_client(
  endpoint: &Endpoint,
  arguments: &[String],
  launch: lua::LaunchState,
) -> Result<(), Box<dyn std::error::Error>> {
  if std::env::var_os(pane::NESTED_CLIENT_ENV).is_some() {
    return Err("nested zmux clients are not supported".into());
  }
  let loaded = configuration_with_source(arguments, launch.clone())?;
  let config = loaded.config;
  let watch_path = loaded.watch_path;
  let mut launch = config.lua.launch_state()?;
  ensure_server(endpoint)?;
  let created_session = prepare_client_session(endpoint, &mut launch, &config)?;
  if let Some(session_name) = launch.session_name.as_deref() {
    config.lua.set_prepared_launch_session(session_name)?;
  }
  client::run(endpoint.clone(), created_session, Vec::new(), config, watch_path, arguments.to_vec())
}

fn prepare_client_session(
  endpoint: &Endpoint,
  launch: &mut lua::LaunchState,
  config: &lua::AppConfig,
) -> Result<bool, Box<dyn std::error::Error>> {
  if !launch.create_if_missing && launch.session_name.is_none() {
    return Ok(false);
  }
  let (columns, rows) = crossterm::terminal::size()?;
  let shell = config
    .default_shell
    .clone()
    .unwrap_or_else(shell::fallback_shell);
  let mut stream = transport::connect(endpoint)?;
  write_frame(
    &mut stream,
    &ClientMessage::Admin(AdminRequest::PrepareSession {
      session_name: launch.session_name.clone(),
      create_if_missing: launch.create_if_missing,
      fail_if_exists: launch.fail_if_exists,
      working_directory: launch.working_directory.clone(),
      shell,
      environment: std::env::vars_os().collect(),
      viewport: Viewport { rows, columns },
    }),
  )?;
  let ServerMessage::AdminResult { result } = read_frame(&mut stream)? else {
    return Err("server returned an unexpected session-preparation response".into());
  };
  let AdminResponse::SessionReady { name, created } = result? else {
    return Err("server returned an unexpected session-preparation result".into());
  };
  launch.session_name = Some(name.clone());
  launch.create_if_missing = false;
  launch.fail_if_exists = false;
  Ok(created)
}

#[derive(serde::Serialize)]
struct KeybindsOutput {
  prefix_key: String,
  bindings: Vec<KeybindOutput>,
}

#[derive(serde::Serialize)]
struct KeybindOutput {
  keys: String,
  description: Option<String>,
}

fn keybinds_json(config: &lua::AppConfig) -> Result<String, serde_json::Error> {
  let output = KeybindsOutput {
    prefix_key: input::key_notation::key_stroke_to_string(&config.prefix_key),
    bindings: config
      .keymap
      .entries()
      .into_iter()
      .map(|(keys, description)| KeybindOutput { keys, description })
      .collect(),
  };
  serde_json::to_string_pretty(&output)
}

fn print_keybinds(config: &lua::AppConfig, json: bool) -> Result<(), Box<dyn std::error::Error>> {
  if json {
    println!("{}", keybinds_json(config)?);
  } else {
    println!("Prefix: {}", input::key_notation::key_stroke_to_string(&config.prefix_key));
    println!("SEQUENCE  DESCRIPTION");
    for (keys, description) in config.keymap.entries() {
      println!("{keys:<9} {}", description.as_deref().unwrap_or("(no description)"));
    }
  }
  Ok(())
}

fn keybinds_configuration(
  arguments: &[String],
) -> Result<lua::AppConfig, Box<dyn std::error::Error>> {
  let launch = lua::LaunchState {
    command: "keybinds".to_owned(),
    working_directory: std::env::current_dir()?,
    ..lua::LaunchState::default()
  };
  configuration(arguments, launch)
}

fn configuration(
  arguments: &[String],
  launch: lua::LaunchState,
) -> Result<lua::AppConfig, Box<dyn std::error::Error>> {
  configuration_with_source(arguments, launch).map(|loaded| loaded.config)
}

fn configuration_with_source(
  arguments: &[String],
  launch: lua::LaunchState,
) -> Result<LoadedConfiguration, Box<dyn std::error::Error>> {
  let explicit_path = std::env::var_os("ZMUX_CONFIG").map(PathBuf::from);
  let path = resolve_config_path(explicit_path.clone(), default_config_path());
  let watch_path = path.clone();
  if let Some(path) = path {
    match fs::metadata(&path) {
      Ok(_) => {
        let config = lua::load_file_with_context(&path, arguments, launch)
          .map_err(|error| format!("could not load {}: {error}", path.display()))?;
        return Ok(LoadedConfiguration {
          config,
          source: Some(path.clone()),
          watch_path: Some(path),
        });
      }
      Err(error) if error.kind() == io::ErrorKind::NotFound && explicit_path.is_none() => {}
      Err(error) => {
        return Err(format!("could not load {}: {error}", path.display()).into());
      }
    }
    if explicit_path.is_some() {
      return Err(format!("could not load {}: file does not exist", path.display()).into());
    }
  }
  let config = lua::load_config_with_context(lua::DEFAULT_CONFIG_SOURCE, arguments, launch)?;
  Ok(LoadedConfiguration {
    config,
    source: None,
    watch_path,
  })
}

const LUA_LS_DEFINITIONS: &str = include_str!("../lua/zmux.lua");
const LUA_LS_CONFIG: &str = include_str!("../assets/luarc.json");
const CONFIG_EXAMPLE_FILES: &[(&str, &str)] = &[
  ("zmux.lua", include_str!("../assets/example-config/zmux.lua")),
  ("opts.lua", include_str!("../assets/example-config/opts.lua")),
  ("keybinds.lua", include_str!("../assets/example-config/keybinds.lua")),
  ("ui/init.lua", include_str!("../assets/example-config/ui/init.lua")),
  ("ui/bars/top.lua", include_str!("../assets/example-config/ui/bars/top.lua")),
  ("ui/bars/bottom.lua", include_str!("../assets/example-config/ui/bars/bottom.lua")),
];
const LUA_LS_VENDOR_ASSETS: &[(&str, &str)] = &[
  ("fun.lua", include_str!("../lua/vendor/fun.lua")),
  ("switch.lua", include_str!("../lua/vendor/switch.lua")),
  ("LICENSES.md", include_str!("../lua/vendor/LICENSES.md")),
];

fn run_config_command(
  command: ConfigCommand,
  arguments: &[String],
) -> Result<(), Box<dyn std::error::Error>> {
  match command {
    ConfigCommand::Init { replace } => {
      let config_path = default_config_path()
        .ok_or("could not determine the default config directory; set HOME or XDG_CONFIG_HOME")?;
      let directory = config_path
        .parent()
        .ok_or("default config path has no parent directory")?;
      let data_directory = default_data_directory()
        .ok_or("could not determine the default data directory; set HOME or XDG_DATA_HOME")?;
      initialize_config_files(directory, &data_directory, replace)?;
    }
    ConfigCommand::Check => {
      let launch = lua::LaunchState {
        command: "config check".to_owned(),
        working_directory: std::env::current_dir()?,
        ..lua::LaunchState::default()
      };
      let loaded = configuration_with_source(arguments, launch)?;
      let version = loaded
        .config
        .config_api_version
        .unwrap_or(lua::CONFIG_API_VERSION);
      let source = loaded.source;
      if let Some(source) = source {
        println!("Configuration is valid (API version {version}): {}", source.display());
      } else {
        println!("Configuration is valid (API version {version}); using built-in defaults.");
      }
    }
  }
  Ok(())
}

fn initialize_config_files(
  directory: &Path,
  data_directory: &Path,
  replace: bool,
) -> Result<(), Box<dyn std::error::Error>> {
  fs::create_dir_all(directory)
    .map_err(|error| format!("could not create {}: {error}", directory.display()))?;
  fs::create_dir_all(data_directory)
    .map_err(|error| format!("could not create {}: {error}", data_directory.display()))?;
  migrate_legacy_definitions(directory, data_directory)?;

  let definitions_path = data_directory.join("defs.lua");
  let current_definitions = match fs::read(&definitions_path) {
    Ok(contents) => Some(contents),
    Err(error) if error.kind() == io::ErrorKind::NotFound => None,
    Err(error) => {
      return Err(format!("could not read {}: {error}", definitions_path.display()).into());
    }
  };

  match current_definitions.as_deref() {
    Some(contents) if contents == LUA_LS_DEFINITIONS.as_bytes() => {
      set_read_only(&definitions_path, true)?;
      println!("LuaLS definitions are up to date: {}", definitions_path.display());
    }
    Some(contents) => {
      let confirmed = if replace {
        true
      } else if !io::stdin().is_terminal() {
        return Err(
          format!(
            "{} contains different definitions; rerun with --replace to update it",
            definitions_path.display()
          )
          .into(),
        );
      } else {
        confirm_definition_replacement(&definitions_path)?
      };
      if confirmed {
        replace_definitions(data_directory, &definitions_path, contents)?;
        println!("Updated LuaLS definitions; previous version saved as defs.old.");
      } else {
        set_read_only(&definitions_path, false)?;
        println!("Kept existing definitions: {}", definitions_path.display());
      }
    }
    None => {
      install_managed_definitions(&definitions_path)?;
      println!("Installed LuaLS definitions: {}", definitions_path.display());
    }
  }

  sync_lua_ls_vendor_libraries(data_directory)?;
  sync_lua_ls_config(directory)?;
  install_example_config_if_missing(directory)?;
  Ok(())
}

fn migrate_legacy_definitions(config_directory: &Path, data_directory: &Path) -> io::Result<()> {
  let legacy_path = config_directory.join("defs.lua");
  let legacy_contents = match fs::read(&legacy_path) {
    Ok(contents) => contents,
    Err(error) if error.kind() == io::ErrorKind::NotFound => {
      return migrate_legacy_definition_backup(config_directory, data_directory);
    }
    Err(error) => return Err(error),
  };
  let definitions_path = data_directory.join("defs.lua");
  match fs::read(&definitions_path) {
    Ok(contents) if contents != legacy_contents => {
      let backup_path = data_directory.join("defs.config.old");
      let staged_backup = stage_file(&backup_path, &legacy_contents)?;
      if let Err(error) = replace_staged_file(&staged_backup, &backup_path) {
        let _ = fs::remove_file(&staged_backup);
        return Err(error);
      }
    }
    Ok(_) => {}
    Err(error) if error.kind() == io::ErrorKind::NotFound => {
      let was_read_only = fs::metadata(&legacy_path)?.permissions().readonly();
      let staged_definitions = stage_file(&definitions_path, &legacy_contents)?;
      if let Err(error) = replace_staged_file(&staged_definitions, &definitions_path) {
        let _ = fs::remove_file(&staged_definitions);
        return Err(error);
      }
      set_read_only(&definitions_path, was_read_only)?;
    }
    Err(error) => return Err(error),
  }
  set_read_only(&legacy_path, false)?;
  fs::remove_file(legacy_path)?;
  migrate_legacy_definition_backup(config_directory, data_directory)
}

fn migrate_legacy_definition_backup(
  config_directory: &Path,
  data_directory: &Path,
) -> io::Result<()> {
  let legacy_path = config_directory.join("defs.old");
  let legacy_contents = match fs::read(&legacy_path) {
    Ok(contents) => contents,
    Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
    Err(error) => return Err(error),
  };
  let backup_path = data_directory.join("defs.old");
  match fs::read(&backup_path) {
    Ok(contents) if contents != legacy_contents => {
      let previous_path = data_directory.join("defs.config.previous.old");
      let staged_previous = stage_file(&previous_path, &legacy_contents)?;
      if let Err(error) = replace_staged_file(&staged_previous, &previous_path) {
        let _ = fs::remove_file(&staged_previous);
        return Err(error);
      }
    }
    Ok(_) => {}
    Err(error) if error.kind() == io::ErrorKind::NotFound => {
      let staged_backup = stage_file(&backup_path, &legacy_contents)?;
      if let Err(error) = replace_staged_file(&staged_backup, &backup_path) {
        let _ = fs::remove_file(&staged_backup);
        return Err(error);
      }
    }
    Err(error) => return Err(error),
  }
  set_read_only(&legacy_path, false)?;
  fs::remove_file(legacy_path)
}

fn sync_lua_ls_config(config_directory: &Path) -> io::Result<()> {
  fs::create_dir_all(config_directory)?;
  let template: serde_json::Value = serde_json::from_str(LUA_LS_CONFIG)
    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
  let config_path = config_directory.join(".luarc.json");
  let current_contents = match fs::read(&config_path) {
    Ok(contents) => Some(contents),
    Err(error) if error.kind() == io::ErrorKind::NotFound => None,
    Err(error) => return Err(error),
  };
  let mut config = match current_contents.as_deref() {
    Some(contents) => serde_json::from_slice(contents)
      .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?,
    None => template.clone(),
  };
  for key in ["runtime.path", "workspace.library"] {
    merge_luarc_paths(&mut config, &template, key)?;
  }
  let updated_contents = serde_json::to_vec_pretty(&config)
    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
  if current_contents.as_deref() == Some(updated_contents.as_slice()) {
    return Ok(());
  }
  if let Some(contents) = current_contents {
    let backup_path = config_path.with_file_name(".luarc.json.old");
    let staged_backup = stage_file(&backup_path, &contents)?;
    if let Err(error) = replace_staged_file(&staged_backup, &backup_path) {
      let _ = fs::remove_file(&staged_backup);
      return Err(error);
    }
  }
  let staged_config = stage_file(&config_path, &updated_contents)?;
  if let Err(error) = replace_staged_file(&staged_config, &config_path) {
    let _ = fs::remove_file(&staged_config);
    return Err(error);
  }
  Ok(())
}

fn merge_luarc_paths(
  config: &mut serde_json::Value,
  template: &serde_json::Value,
  key: &str,
) -> io::Result<()> {
  let defaults = template
    .get(key)
    .and_then(serde_json::Value::as_array)
    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("invalid bundled {key}")))?;
  let object = config.as_object_mut().ok_or_else(|| {
    io::Error::new(io::ErrorKind::InvalidData, "LuaLS config must be a JSON object")
  })?;
  let paths = object
    .entry(key)
    .or_insert_with(|| serde_json::Value::Array(Vec::new()))
    .as_array_mut()
    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("{key} must be an array")))?;
  for path in defaults {
    if !paths.contains(path) {
      paths.push(path.clone());
    }
  }
  Ok(())
}

fn sync_lua_ls_data_files(data_directory: &Path) -> io::Result<()> {
  fs::create_dir_all(data_directory)?;
  sync_managed_lua_ls_file(&data_directory.join("defs.lua"), LUA_LS_DEFINITIONS.as_bytes())?;
  sync_lua_ls_vendor_libraries(data_directory)
}

fn sync_lua_ls_vendor_libraries(data_directory: &Path) -> io::Result<()> {
  let vendor_directory = data_directory.join("vendor");
  fs::create_dir_all(&vendor_directory)?;
  for (name, source) in LUA_LS_VENDOR_ASSETS {
    sync_managed_lua_ls_file(&vendor_directory.join(name), source.as_bytes())?;
  }
  Ok(())
}

fn sync_managed_lua_ls_file(path: &Path, contents: &[u8]) -> io::Result<()> {
  let current_contents = match fs::read(path) {
    Ok(current_contents) if current_contents == contents => {
      return set_read_only(path, true);
    }
    Ok(current_contents) => {
      if !fs::metadata(path)?.permissions().readonly() {
        return Ok(());
      }
      Some(current_contents)
    }
    Err(error) if error.kind() == io::ErrorKind::NotFound => None,
    Err(error) => return Err(error),
  };

  if let Some(current_contents) = current_contents {
    let file_name = path
      .file_name()
      .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "managed file has no filename"))?;
    let backup_name = if file_name == "defs.lua" {
      "defs.old".to_owned()
    } else {
      format!("{}.old", file_name.to_string_lossy())
    };
    let backup_path = path.with_file_name(backup_name);
    let staged_backup = stage_file(&backup_path, &current_contents)?;
    if let Err(error) = replace_staged_file(&staged_backup, &backup_path) {
      let _ = fs::remove_file(&staged_backup);
      return Err(error);
    }
  }

  let staged = stage_file(path, contents)?;
  if let Err(error) = replace_staged_file(&staged, path) {
    let _ = fs::remove_file(&staged);
    return Err(error);
  }
  set_read_only(path, true)
}

fn confirm_definition_replacement(path: &Path) -> io::Result<bool> {
  eprint!("Replace {}? The current file will be saved as defs.old [y/N] ", path.display());
  io::stderr().flush()?;
  let mut response = String::new();
  io::stdin().read_line(&mut response)?;
  Ok(matches!(response.trim().to_ascii_lowercase().as_str(), "y" | "yes"))
}

fn install_managed_definitions(path: &Path) -> io::Result<()> {
  let staged = stage_file(path, LUA_LS_DEFINITIONS.as_bytes())?;
  if let Err(error) = replace_staged_file(&staged, path) {
    let _ = fs::remove_file(&staged);
    return Err(error);
  }
  set_read_only(path, true)
}

fn replace_definitions(directory: &Path, path: &Path, current_contents: &[u8]) -> io::Result<()> {
  let staged_definitions = stage_file(path, LUA_LS_DEFINITIONS.as_bytes())?;
  let backup_path = directory.join("defs.old");
  let staged_backup = match stage_file(&backup_path, current_contents) {
    Ok(path) => path,
    Err(error) => {
      let _ = fs::remove_file(&staged_definitions);
      return Err(error);
    }
  };

  if let Err(error) = replace_staged_file(&staged_backup, &backup_path) {
    let _ = fs::remove_file(&staged_backup);
    let _ = fs::remove_file(&staged_definitions);
    return Err(error);
  }
  if let Err(error) = replace_staged_file(&staged_definitions, path) {
    let _ = fs::remove_file(&staged_definitions);
    return Err(error);
  }
  set_read_only(path, true)
}

fn install_example_config_if_missing(directory: &Path) -> io::Result<()> {
  let config_path = directory.join("zmux.lua");
  if config_path.exists() {
    println!("Preserved existing config: {}", config_path.display());
    return Ok(());
  }
  for (name, contents) in CONFIG_EXAMPLE_FILES {
    install_file_if_missing(directory, name, contents.as_bytes())?;
  }
  Ok(())
}

fn install_file_if_missing(directory: &Path, name: &str, contents: &[u8]) -> io::Result<()> {
  let path = directory.join(name);
  if let Some(parent) = path.parent() {
    fs::create_dir_all(parent)?;
  }
  let mut file = match fs::OpenOptions::new()
    .write(true)
    .create_new(true)
    .open(&path)
  {
    Ok(file) => file,
    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
      println!("Preserved existing file: {}", path.display());
      return Ok(());
    }
    Err(error) => return Err(error),
  };
  if let Err(error) = file.write_all(contents).and_then(|()| file.sync_all()) {
    drop(file);
    let _ = fs::remove_file(&path);
    return Err(error);
  }
  println!("Installed: {}", path.display());
  Ok(())
}

fn stage_file(destination: &Path, contents: &[u8]) -> io::Result<PathBuf> {
  for sequence in 0..100 {
    let file_name = destination
      .file_name()
      .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "destination has no filename"))?;
    let staged_name =
      format!(".{}.{}.{}.tmp", file_name.to_string_lossy(), std::process::id(), sequence);
    let staged = destination
      .parent()
      .unwrap_or_else(|| Path::new("."))
      .join(staged_name);
    let mut file = match fs::OpenOptions::new()
      .write(true)
      .create_new(true)
      .open(&staged)
    {
      Ok(file) => file,
      Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
      Err(error) => return Err(error),
    };
    if let Err(error) = file.write_all(contents).and_then(|()| file.sync_all()) {
      drop(file);
      let _ = fs::remove_file(&staged);
      return Err(error);
    }
    return Ok(staged);
  }
  Err(io::Error::new(io::ErrorKind::AlreadyExists, "could not allocate a temporary config file"))
}

fn replace_staged_file(staged: &Path, destination: &Path) -> io::Result<()> {
  #[cfg(windows)]
  if destination.exists() {
    set_read_only(destination, false)?;
    fs::remove_file(destination)?;
  }
  fs::rename(staged, destination)
}

fn set_read_only(path: &Path, read_only: bool) -> io::Result<()> {
  let mut permissions = fs::metadata(path)?.permissions();
  permissions.set_readonly(read_only);
  fs::set_permissions(path, permissions)
}

#[cfg(test)]
mod tests {
  use super::{
    Command,
    ConfigPlatform,
    LUA_LS_DEFINITIONS,
    LUA_LS_VENDOR_ASSETS,
    config_path_for,
    data_directory_for,
    headless::ScriptInput,
    initialize_config_files,
    keybinds_json,
    lua,
    migrate_legacy_definitions,
    parse_args,
    resolve_config_path,
    set_read_only,
    sync_lua_ls_config,
    sync_lua_ls_data_files,
  };

  #[test]
  fn lua_ls_data_files_are_installed_and_updated_with_backups() {
    let directory = std::env::temp_dir().join(format!(
      "zmux-lua-ls-data-test-{}-{}",
      std::process::id(),
      std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos(),
    ));
    sync_lua_ls_data_files(&directory).expect("install LuaLS data files");
    assert_eq!(
      std::fs::read_to_string(directory.join("defs.lua")).expect("read definitions"),
      LUA_LS_DEFINITIONS,
    );
    for (name, source) in LUA_LS_VENDOR_ASSETS {
      assert_eq!(
        std::fs::read_to_string(directory.join("vendor").join(name)).expect("read vendor library"),
        *source,
      );
    }

    let definitions_path = directory.join("defs.lua");
    set_read_only(&definitions_path, false).expect("make definitions writable");
    std::fs::write(&definitions_path, "previous managed version").expect("modify definitions");
    set_read_only(&definitions_path, true).expect("mark old definitions as managed");
    sync_lua_ls_data_files(&directory).expect("update LuaLS data files");
    assert_eq!(
      std::fs::read_to_string(directory.join("defs.old")).expect("read previous definitions"),
      "previous managed version",
    );
    assert_eq!(
      std::fs::read_to_string(&definitions_path).expect("read refreshed definitions"),
      LUA_LS_DEFINITIONS,
    );
    set_read_only(&definitions_path, false).expect("make definitions writable for cleanup");
    for (name, _) in LUA_LS_VENDOR_ASSETS {
      set_read_only(&directory.join("vendor").join(name), false)
        .expect("make vendor library writable for cleanup");
    }
    std::fs::remove_dir_all(directory).expect("remove LuaLS data test directory");
  }

  #[test]
  fn config_init_separates_config_files_from_lua_ls_data_files() {
    let root = std::env::temp_dir().join(format!(
      "zmux-config-init-layout-test-{}-{}",
      std::process::id(),
      std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos(),
    ));
    let config_directory = root.join("config");
    let data_directory = root.join("data");
    initialize_config_files(&config_directory, &data_directory, false)
      .expect("initialize split config and data directories");

    assert!(config_directory.join(".luarc.json").exists());
    assert!(config_directory.join("zmux.lua").exists());
    assert!(config_directory.join("opts.lua").exists());
    assert!(config_directory.join("keybinds.lua").exists());
    assert!(config_directory.join("ui/bars/top.lua").exists());
    assert!(config_directory.join("ui/bars/bottom.lua").exists());
    assert!(!config_directory.join("zmux.lua.example").exists());
    assert!(!config_directory.join("defs.lua").exists());
    assert!(data_directory.join("defs.lua").exists());
    for (name, _) in LUA_LS_VENDOR_ASSETS {
      assert!(data_directory.join("vendor").join(name).exists());
    }
    set_read_only(&data_directory.join("defs.lua"), false)
      .expect("make definitions writable for cleanup");
    for (name, _) in LUA_LS_VENDOR_ASSETS {
      set_read_only(&data_directory.join("vendor").join(name), false)
        .expect("make vendor file writable for cleanup");
    }
    std::fs::remove_dir_all(root).expect("remove config init test directory");
  }

  #[test]
  fn legacy_definitions_move_from_config_to_data_directory() {
    let root = std::env::temp_dir().join(format!(
      "zmux-lua-ls-migration-test-{}-{}",
      std::process::id(),
      std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos(),
    ));
    let config_directory = root.join("config");
    let data_directory = root.join("data");
    std::fs::create_dir_all(&config_directory).expect("create config directory");
    std::fs::create_dir_all(&data_directory).expect("create data directory");
    let legacy_path = config_directory.join("defs.lua");
    std::fs::write(&legacy_path, "previous definitions").expect("write legacy definitions");
    set_read_only(&legacy_path, true).expect("mark legacy definitions managed");

    migrate_legacy_definitions(&config_directory, &data_directory).expect("migrate definitions");

    assert!(!legacy_path.exists());
    assert_eq!(
      std::fs::read_to_string(data_directory.join("defs.lua")).expect("read migrated definitions"),
      "previous definitions",
    );
    let migrated_path = data_directory.join("defs.lua");
    assert!(
      std::fs::metadata(&migrated_path)
        .expect("stat migrated definitions")
        .permissions()
        .readonly()
    );
    set_read_only(&migrated_path, false).expect("make migrated definitions writable for cleanup");
    std::fs::remove_dir_all(root).expect("remove migration test directory");
  }

  #[test]
  fn lua_ls_config_adds_data_paths_and_preserves_user_settings() {
    let directory = std::env::temp_dir().join(format!(
      "zmux-lua-ls-config-test-{}-{}",
      std::process::id(),
      std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos(),
    ));
    sync_lua_ls_config(&directory).expect("install LuaLS config");

    let config_path = directory.join(".luarc.json");
    let mut config: serde_json::Value =
      serde_json::from_slice(&std::fs::read(&config_path).expect("read LuaLS config"))
        .expect("parse LuaLS config");
    config["diagnostics.disable"] = serde_json::json!(["unused-local"]);
    config["workspace.library"]
      .as_array_mut()
      .expect("workspace library paths")
      .retain(|path| path != "${env:XDG_DATA_HOME}/zmux");
    std::fs::write(
      &config_path,
      serde_json::to_vec_pretty(&config).expect("serialize customized LuaLS config"),
    )
    .expect("write customized LuaLS config");
    sync_lua_ls_config(&directory).expect("merge managed paths into LuaLS config");

    let updated: serde_json::Value =
      serde_json::from_slice(&std::fs::read(&config_path).expect("read updated LuaLS config"))
        .expect("parse updated LuaLS config");
    assert_eq!(updated["diagnostics.disable"], serde_json::json!(["unused-local"]));
    assert!(
      updated["workspace.library"]
        .as_array()
        .expect("workspace library paths")
        .iter()
        .any(|path| path == "${env:XDG_DATA_HOME}/zmux")
    );
    assert!(directory.join(".luarc.json.old").exists());
    std::fs::remove_dir_all(directory).expect("remove LuaLS config test directory");
  }

  #[test]
  fn config_location_uses_standard_platform_directories() {
    let home = std::path::Path::new("/home/test");
    // Unix-style paths are only absolute (and so only meaningful) on Unix.
    #[cfg(unix)]
    {
      assert_eq!(
        config_path_for(ConfigPlatform::Unix, None, Some(home), None),
        Some(std::path::PathBuf::from("/home/test/.config/zmux/zmux.lua")),
      );
      assert_eq!(
        config_path_for(
          ConfigPlatform::Unix,
          Some(std::path::Path::new("/tmp/config")),
          Some(home),
          None,
        ),
        Some(std::path::PathBuf::from("/tmp/config/zmux/zmux.lua")),
      );
      assert_eq!(
        config_path_for(ConfigPlatform::Other, None, Some(home), None),
        Some(std::path::PathBuf::from("/home/test/.config/zmux/zmux.lua")),
      );
    }
    #[cfg(target_os = "macos")]
    {
      assert_eq!(
        config_path_for(ConfigPlatform::MacOs, None, Some(home), None),
        Some(std::path::PathBuf::from("/home/test/Library/Application Support/zmux/zmux.lua")),
      );
    }
    assert_eq!(
      config_path_for(
        ConfigPlatform::Windows,
        None,
        Some(home),
        Some(std::path::Path::new("C:/Users/test/AppData/Roaming")),
      ),
      Some(std::path::PathBuf::from("C:/Users/test/AppData/Roaming/zmux/zmux.lua")),
    );
  }

  #[test]
  fn data_location_uses_standard_platform_directories() {
    let home = std::path::Path::new("/home/test");
    // Unix-style paths are only absolute (and so only meaningful) on Unix.
    #[cfg(unix)]
    {
      assert_eq!(
        data_directory_for(ConfigPlatform::Unix, None, Some(home), None),
        Some(std::path::PathBuf::from("/home/test/.local/share/zmux")),
      );
      assert_eq!(
        data_directory_for(
          ConfigPlatform::Unix,
          Some(std::path::Path::new("/tmp/data")),
          Some(home),
          None,
        ),
        Some(std::path::PathBuf::from("/tmp/data/zmux")),
      );
    }
    #[cfg(target_os = "macos")]
    {
      assert_eq!(
        data_directory_for(ConfigPlatform::MacOs, None, Some(home), None),
        Some(std::path::PathBuf::from("/home/test/Library/Application Support/zmux")),
      );
    }
    assert_eq!(
      data_directory_for(
        ConfigPlatform::Windows,
        None,
        Some(home),
        Some(std::path::Path::new("C:/Users/test/AppData/Local")),
      ),
      Some(std::path::PathBuf::from("C:/Users/test/AppData/Local/zmux")),
    );
  }

  #[test]
  fn relative_xdg_data_home_is_ignored() {
    assert_eq!(
      data_directory_for(
        ConfigPlatform::Unix,
        Some(std::path::Path::new("relative/data")),
        Some(std::path::Path::new("/home/test")),
        None,
      ),
      Some(std::path::PathBuf::from("/home/test/.local/share/zmux")),
    );
  }

  #[test]
  fn explicit_config_path_overrides_platform_default() {
    assert_eq!(
      resolve_config_path(
        Some(std::path::PathBuf::from("/custom/zmux.lua")),
        Some(std::path::PathBuf::from("/home/test/.config/zmux/zmux.lua")),
      ),
      Some(std::path::PathBuf::from("/custom/zmux.lua")),
    );
  }

  #[test]
  fn relative_xdg_config_home_is_ignored() {
    assert_eq!(
      config_path_for(
        ConfigPlatform::Unix,
        Some(std::path::Path::new("relative/config")),
        Some(std::path::Path::new("/home/test")),
        None,
      ),
      Some(std::path::PathBuf::from("/home/test/.config/zmux/zmux.lua")),
    );
  }

  // Developer approved: do not remove.
  #[test]
  fn cli_requires_a_command() {
    let error = parse_args(std::iter::empty())
      .err()
      .expect("empty arguments must be rejected");

    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    assert!(error.to_string().contains("a command is required"));
    assert!(error.to_string().contains("zmux --help"));
  }

  // Developer approved: do not remove.
  #[test]
  fn new_can_create_or_attach_a_named_session() {
    let options = parse_args(
      ["new", "12", "--strict", "--path", "/work/project", "--socket", "project"]
        .map(str::to_owned)
        .into_iter(),
    )
    .expect("valid new command");

    assert!(
      matches!(&options.command, Command::New { session_name: Some(name), strict: true, .. } if name == "12")
    );
    assert_eq!(options.socket_instance, "project");
    assert!(
      matches!(&options.command, Command::New { path: Some(path), .. } if path == std::path::Path::new("/work/project"))
    );
  }

  // Developer approved: do not remove.
  #[test]
  fn workspace_list_accepts_session_and_socket_options() {
    let options = parse_args(
      ["workspace", "list", "project", "--socket", "named"]
        .map(str::to_owned)
        .into_iter(),
    )
    .expect("valid workspace list command");

    assert!(matches!(options.command, Command::WorkspaceList(ref session) if session == "project"));
    assert_eq!(options.socket_instance, "named");
    assert!(parse_args(["workspace", "list"].map(str::to_owned).into_iter()).is_err());
  }

  #[test]
  fn last_subcommands_accept_targets_and_socket_options() {
    let tab = parse_args(
      ["tab", "last", "project:main", "--socket", "named"]
        .map(str::to_owned)
        .into_iter(),
    )
    .expect("valid tab last command");
    assert!(matches!(tab.command, Command::TabLast(ref id) if id == "project:main"));
    assert_eq!(tab.socket_instance, "named");

    let workspace = parse_args(
      ["workspace", "last", "project"]
        .map(str::to_owned)
        .into_iter(),
    )
    .expect("valid workspace last command");
    assert!(
      matches!(workspace.command, Command::WorkspaceLast(ref session) if session == "project")
    );
  }

  // Developer approved: do not remove.
  #[test]
  fn run_accepts_script_arguments_and_launch_options() {
    let options = parse_args(
      ["run", "--path", "/work", "--socket", "named", "script.lua", "one", "two"]
        .map(str::to_owned)
        .into_iter(),
    )
    .expect("valid run command");
    assert!(
      matches!(options.command, Command::Run { ref source, ref arguments, ref path } if source == &ScriptInput::File("script.lua".into()) && path.as_deref() == Some(std::path::Path::new("/work")) && arguments == &["one", "two"])
    );
    assert_eq!(options.socket_instance, "named");
  }

  // Developer approved: do not remove.
  #[test]
  fn run_accepts_inline_source_and_preserves_following_arguments() {
    let options = parse_args(
      ["run", "--socket", "script-socket", "--string", "print(args[1])", "first", "--flag"]
        .map(str::to_owned)
        .into_iter(),
    )
    .expect("valid inline script command");
    assert!(
      matches!(options.command, Command::Run { ref source, ref arguments, .. } if source == &ScriptInput::Source("print(args[1])".to_owned()) && arguments == &["first", "--flag"])
    );
    assert_eq!(options.socket_instance, "script-socket");
  }

  // Developer approved: do not remove.
  #[test]
  fn cli_rejects_invalid_session_names_and_arguments() {
    assert!(parse_args(["new", ""].map(str::to_owned).into_iter()).is_err());
    assert!(
      parse_args(
        ["new", "--attach", "project"]
          .map(str::to_owned)
          .into_iter()
      )
      .is_err()
    );
    assert!(parse_args(["attach", "project"].map(str::to_owned).into_iter()).is_ok());
    assert!(parse_args(["new", "--socket"].map(str::to_owned).into_iter()).is_err());
  }

  #[test]
  fn list_attach_accepts_an_optional_initial_query() {
    let bare = parse_args(["list", "-a"].map(str::to_owned).into_iter())
      .expect("list attach without a query");
    assert!(matches!(bare.command, Command::List {
      attach: true,
      query: None,
      json: false
    }));

    for spelling in [["list", "--attach", "work"].as_slice(), ["list", "-a", "work"].as_slice()] {
      let options = parse_args(spelling.iter().map(|argument| (*argument).to_owned()))
        .expect("list attach with a separated query");
      assert!(
        matches!(&options.command, Command::List { attach: true, query: Some(query), json: false } if query == "work")
      );
    }

    let escaped = parse_args(
      ["list", "--attach=-dash", "--socket", "named"]
        .map(str::to_owned)
        .into_iter(),
    )
    .expect("escaped leading-dash query");
    assert!(
      matches!(&escaped.command, Command::List { attach: true, query: Some(query), json: false } if query == "-dash")
    );
    assert_eq!(escaped.socket_instance, "named");
  }

  #[test]
  fn list_attach_strips_control_characters_and_the_last_flag_wins() {
    let stripped = parse_args(["list", "-a", "wo\nrk"].map(str::to_owned).into_iter())
      .expect("list attach with a control character");
    assert!(
      matches!(&stripped.command, Command::List { attach: true, query: Some(query), json: false } if query == "work")
    );

    let last = parse_args(
      ["list", "-a", "first", "--attach=second"]
        .map(str::to_owned)
        .into_iter(),
    )
    .expect("last list attach query wins");
    assert!(
      matches!(&last.command, Command::List { attach: true, query: Some(query), json: false } if query == "second")
    );

    let cleared = parse_args(["list", "-a", "first", "-a"].map(str::to_owned).into_iter())
      .expect("later bare attach clears the query");
    assert!(matches!(cleared.command, Command::List {
      attach: true,
      query: None,
      json: false
    }));

    let empty = parse_args(["list", "--attach=\n"].map(str::to_owned).into_iter())
      .expect("empty stripped query");
    assert!(matches!(empty.command, Command::List {
      attach: true,
      query: None,
      json: false
    }));
  }

  #[test]
  fn list_attach_rejects_unescaped_leading_dashes_and_ignores_extra_values() {
    assert!(
      parse_args(["list", "-a", "-dash"].map(str::to_owned).into_iter()).is_err(),
      "leading dashes require the attached form"
    );
    assert!(
      parse_args(["list", "work"].map(str::to_owned).into_iter()).is_err(),
      "plain list must still reject a query"
    );

    let socket = parse_args(
      ["list", "-a", "--socket", "named"]
        .map(str::to_owned)
        .into_iter(),
    )
    .expect("socket option after bare attach");
    assert!(matches!(&socket.command, Command::List {
      attach: true,
      query: None,
      json: false
    }));
    assert_eq!(socket.socket_instance, "named");

    let extra = parse_args(
      ["list", "-a", "work", "ignored"]
        .map(str::to_owned)
        .into_iter(),
    )
    .expect("extra value after attach");
    assert!(
      matches!(&extra.command, Command::List { attach: true, query: Some(query), json: false } if query == "work")
    );
  }

  // Developer approved: do not remove.
  #[test]
  fn keybinds_accepts_optional_json_output_flag() {
    let plain = parse_args(["keybinds"].map(str::to_owned).into_iter()).expect("keybind command");
    let json = parse_args(["keybinds", "--json"].map(str::to_owned).into_iter())
      .expect("JSON keybind command");

    assert!(matches!(plain.command, Command::Keybinds { json: false }));
    assert!(matches!(json.command, Command::Keybinds { json: true }));
    assert!(parse_args(["keybinds", "--yaml"].map(str::to_owned).into_iter()).is_err());
  }

  // Developer approved: do not remove.
  #[test]
  fn keybinds_json_is_pretty_printed_and_includes_prefix_and_descriptions() {
    let config = lua::load_config(
      "opt.prefix_key = '<C-x>'\ncmd.key.bind('z', function() end)\ncmd.key.bind('a', function() end, { desc = 'Create tab' })",
    )
    .expect("valid keybind config");

    assert_eq!(
      keybinds_json(&config).expect("serialize keybinds"),
      r#"{
  "prefix_key": "<C-x>",
  "bindings": [
    {
      "keys": "a",
      "description": "Create tab"
    },
    {
      "keys": "z",
      "description": null
    }
  ]
}"#
    );
  }
}
