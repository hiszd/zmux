//! Agent skill installation (`zmux skill setup|status|remove|show`).
//!
//! The installed `SKILL.md` is a stub that reads its guide from the
//! `zmux` binary (`zmux skill show`), so upgrading zmux updates what
//! agents know without re-running setup. A session-start hook
//! tells the agent it is running inside zmux; agents that block new hooks
//! (Codex, Claude Code) require the user to approve/trust them, which the
//! setup output and docs spell out.

use std::{
  fs,
  path::{
    Path,
    PathBuf,
  },
};

pub struct SkillOptions {
  pub action: String,
  pub agents: Vec<String>,
  pub project: bool,
  pub dry_run: bool,
  pub force: bool,
  pub json: bool,
}

struct Agent {
  name: &'static str,
  key: &'static str,
  program: &'static str,
  hook_file: Option<(&'static str, &'static str)>, // (relative path under config dir, label)
}

const AGENTS: &[Agent] = &[
  Agent {
    name: "Claude Code",
    key: "claude",
    program: "claude",
    hook_file: Some(("settings.json", "hooks")),
  },
  Agent {
    name: "Codex",
    key: "codex",
    program: "codex",
    hook_file: Some(("hooks.json", "hooks")),
  },
  Agent {
    name: "OpenCode",
    key: "opencode",
    program: "opencode",
    hook_file: None,
  },
  Agent {
    name: "Pi",
    key: "pi",
    program: "pi",
    hook_file: None,
  },
];

const SKILL_MARKER: &str = "zmux-skill";

fn skill_content() -> String {
  format!(
    "---\nname: zmux\ndescription: >\n  Drive and debug zmux terminal sessions from an agent:\n  create command tabs, wait for them, capture their output, send input,\n  and read program status. Use when running inside a zmux Tab or when\n  asked to work with zmux sessions, tabs, or terminals.\n---\n\n<!-- {SKILL_MARKER} v{version} -->\n\n# zmux\n\nYou are running inside zmux, a terminal multiplexer. Its Tabs are\nPTY-backed terminals; drive them with the `zmux` CLI and with headless\nLua (`zmux run`).\n\nRead the full agent guide from the installed binary, which is always\nup to date with the server you are talking to:\n\n```\nzmux skill show\n```\n\nIf the `zmux` command is not on your `PATH`, it should be: zmux puts the\nserver's bin directory on your `PATH` and sets `ZMUX_TAB`,\n`ZMUX_WORKSPACE`, and `ZMUX_SESSION` in your environment. Those three\nvariables identify the Tab you are running in; use them instead of\ndiscovering context.\n\nIf you were not told you are in zmux (fresh agent session, hook not yet\napproved), check `ZMUX_TAB` in your environment \u{2014} if set, you are in\na zmux Tab and `zmux skill show` is your guide.\n",
    version = env!("CARGO_PKG_VERSION"),
  )
}

pub(crate) const AGENT_GUIDE: &str = r#"# zmux agent guide

zmux is a terminal multiplexer: one background Server owns Sessions,
each Session has Workspaces, and each Workspace has Tabs. Every Tab is
one PTY. There are no splits: one PTY per Tab, and new Tabs are how you
parallelize.

## Where you are

Every Tab's PTY environment carries:

  ZMUX_TAB        id of your Tab
  ZMUX_WORKSPACE  id of your Workspace
  ZMUX_SESSION    id of your Session
  ZMUX_BIN_DIR    directory holding the server's `zmux` binary (on PATH)

With no options, `zmux tab` commands need explicit ids; list them with
`zmux tab list WORKSPACE` and `zmux workspace list SESSION`.

## The agent loop (create, wait, capture, fix, remove)

Commands run in their own Tab; when the command exits, the Tab is
retained so you can read its output and exit code:

  TAB=$(zmux tab create WORKSPACE --name tests --json -- sh -c 'make test' | jq -r .id)
  zmux tab wait --for 10m TAB    # exits with the command's own status
  zmux tab capture TAB --trim | grep -- '--- FAIL'
  zmux tab remove TAB

- `zmux tab create WORKSPACE -- COMMAND...` runs COMMAND directly (no
  shell parsing; use `sh -c '...'` for pipes). Without `-- COMMAND` it
  opens a shell. Command Tabs are retained after exit, FIFO, up to 10
  exited Tabs per Workspace; running Tabs are never evicted.
- Headless and CLI creates are background by default: they never change
  the active Workspace or Tab. Pass `--focus` (CLI) or `focus = true`
  (Lua) to make the new Tab/Workspace active, or use `tab focus` /
  `cmd.tab.focus` afterwards.
- `zmux tab wait TAB` blocks until the process exits and exits with the
  process's status. `--for 10m` gives up after 10 minutes (exit 1).
- `zmux tab capture TAB` prints the Tab's screen and scrollback as
  text. `--trim` drops trailing blank lines, `--unwrap` joins
  soft-wrapped lines, `--json` returns {text, rows, columns, exit_code}.
  Full-screen programs show only their current screen.
- `zmux tab send TAB TEXT` types text; `--submit` pastes and presses
  Enter as one unit. `zmux tab send-key TAB enter` presses named keys
  (`ctrl+c`, `shift+left`, ...). For exact text on non-US layouts use
  `send`, not `send-key`.
- `zmux tab list WORKSPACE` shows id, name, foreground process, and
  exit code (`-` while running). Program status (below) appears in
  `--json` output as `program_status`.

Intervals: wait and capture poll the Server at 100ms; that is the
Server's own polling cadence.

## Lua (headless)

`zmux run script.lua` runs Lua against the Server without a TUI:

  local tab_id
  cmd.tab.create({ workspace = "12", command = { "make", "test" },
                   callback = function(id) tab_id = id end })
  local result = cmd.tab.wait({ id = tab_id, workspace = "12",
                                timeout_ms = 600000 })
  local capture = cmd.tab.capture({ id = tab_id, trim = true })
  print(capture.text)

cmd.tab.send/cmd.tab.send_key mirror the CLI. cmd.tab.list returns
exit_code only for exited Tabs. cmd.tab.create/cmd.workspace.create
do not change focus unless `focus = true` is given.

## Program status (OSC 7501)

Programs can report what they are doing by writing
`ESC ] 7501 ; state=working:app=make:msg=<base64> ESC \`. zmux parses
this and shows `program_status` ({state, app, kind, message}) in tab
listings and the g.tabs snapshot. States: idle, working, done,
blocked, error. Query support with `OSC 7501 ; ?` (zmux replies).

## Session output

Warnings (a request that succeeded without changing state) go to stdout
and exit zero; errors go to stderr and exit nonzero. `tab wait` is the
one exception: it exits with the child's status.

## Limits

- One socket instance per Server; `--socket NAME` everywhere selects it.
- Capture is plain text only.
- Exited command Tabs are retained (FIFO, 10 per Workspace); remove
  them with `zmux tab remove` when you are done.
- No splits, no multi-host: one local Server per socket instance.
"#;

fn home_dir() -> Option<PathBuf> {
  std::env::var_os("HOME")
    .or_else(|| std::env::var_os("USERPROFILE"))
    .map(PathBuf::from)
}

fn config_dir(agent: &Agent) -> Option<PathBuf> {
  let home = home_dir()?;
  match agent.key {
    "claude" => {
      if let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR") {
        return Some(PathBuf::from(dir));
      }
      Some(home.join(".claude"))
    }
    "codex" => {
      if let Some(dir) = std::env::var_os("CODEX_HOME") {
        return Some(PathBuf::from(dir));
      }
      Some(home.join(".codex"))
    }
    _ => Some(home.join(".agents")),
  }
}

fn on_path(program: &str) -> bool {
  let Some(path) = std::env::var_os("PATH") else {
    return false;
  };
  #[cfg(windows)]
  let candidates = [program.to_owned(), format!("{program}.exe")];
  #[cfg(not(windows))]
  let candidates = [program.to_owned()];
  std::env::split_paths(&path)
    .flat_map(|dir| candidates.iter().map(move |name| dir.join(name)))
    .any(|path| path.is_file())
}

fn agent_found(agent: &Agent, project: bool, _cwd: &Path) -> bool {
  if project {
    return true;
  }
  config_dir(agent).is_some_and(|dir| dir.is_dir()) || on_path(agent.program)
}

fn skill_dir(agent: &Agent, project: bool, cwd: &Path) -> Option<PathBuf> {
  if project {
    if agent.key == "claude" {
      return Some(cwd.join(".claude/skills/zmux"));
    }
    return Some(cwd.join(".agents/skills/zmux"));
  }
  if agent.key == "claude" {
    Some(config_dir(agent)?.join("skills/zmux"))
  } else {
    // Codex, OpenCode, and Pi all read skills from ~/.agents/skills.
    Some(home_dir()?.join(".agents/skills/zmux"))
  }
}

fn hook_path(agent: &Agent, project: bool, _cwd: &Path) -> Option<PathBuf> {
  if project {
    return None;
  }
  let (relative, _) = agent.hook_file?;
  Some(config_dir(agent)?.join(relative))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
  Current,
  Outdated,
  Missing,
  Foreign,
  Unsupported,
  Unreadable,
}

impl State {
  fn as_str(self) -> &'static str {
    match self {
      State::Current => "current",
      State::Outdated => "outdated",
      State::Missing => "missing",
      State::Foreign => "foreign",
      State::Unsupported => "unsupported",
      State::Unreadable => "unreadable",
    }
  }
}

fn skill_state(dir: &Path) -> State {
  let file = dir.join("SKILL.md");
  let Ok(content) = fs::read_to_string(&file) else {
    return if file.exists() {
      State::Unreadable
    } else {
      State::Missing
    };
  };
  if !content.contains(SKILL_MARKER) {
    return State::Foreign;
  }
  if content.contains(&format!("{SKILL_MARKER} v{}", env!("CARGO_PKG_VERSION"))) {
    State::Current
  } else {
    State::Outdated
  }
}

const HOOK_COMMAND: &str = "zmux skill context";

fn hook_state(path: &Option<PathBuf>) -> State {
  let Some(path) = path else {
    return State::Unsupported;
  };
  let Ok(text) = fs::read_to_string(path) else {
    return if path.exists() {
      State::Unreadable
    } else {
      State::Missing
    };
  };
  let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
    return State::Unreadable;
  };
  if json_has_hook(&value) {
    State::Current
  } else {
    State::Missing
  }
}

fn json_has_hook(value: &serde_json::Value) -> bool {
  value
    .pointer("/hooks/SessionStart")
    .and_then(|entry| entry.as_array())
    .is_some_and(|entries| {
      entries.iter().any(|entry| {
        entry
          .pointer("/hooks")
          .and_then(|hooks| hooks.as_array())
          .is_some_and(|hooks| {
            hooks.iter().any(|hook| {
              hook
                .get("command")
                .and_then(|command| command.as_str())
                .is_some_and(|command| command.contains("zmux skill"))
            })
          })
      })
    })
}

fn hook_value() -> serde_json::Value {
  serde_json::json!({
    "matcher": "",
    "hooks": [{ "type": "command", "command": HOOK_COMMAND }],
  })
}

/// Adds the zmux SessionStart hook to a settings JSON value, preserving
/// everything else. Returns true when the value changed.
fn add_hook(value: &mut serde_json::Value) -> bool {
  if json_has_hook(value) {
    return false;
  }
  let root = value.as_object_mut().expect("settings root is an object");
  let hooks = root
    .entry("hooks".to_owned())
    .or_insert_with(|| serde_json::json!({}));
  let hooks = hooks.as_object_mut().expect("hooks is an object");
  let session_start = hooks
    .entry("SessionStart".to_owned())
    .or_insert_with(|| serde_json::json!([]));
  session_start
    .as_array_mut()
    .expect("SessionStart is an array")
    .push(hook_value());
  true
}

/// Removes zmux SessionStart hooks from a settings JSON value, dropping
/// empty containers. Returns true when the value changed.
fn remove_hook(value: &mut serde_json::Value) -> bool {
  let Some(session_start) = value.pointer_mut("/hooks/SessionStart") else {
    return false;
  };
  let Some(entries) = session_start.as_array_mut() else {
    return false;
  };
  let before = entries.len();
  entries.retain(|entry| {
    !entry
      .pointer("/hooks")
      .and_then(|hooks| hooks.as_array())
      .is_some_and(|hooks| {
        hooks.iter().any(|hook| {
          hook
            .get("command")
            .and_then(|command| command.as_str())
            .is_some_and(|command| command.contains("zmux skill"))
        })
      })
  });
  if entries.len() == before {
    return false;
  }
  if entries.is_empty()
    && let Some(hooks) = value
      .pointer_mut("/hooks")
      .and_then(|hooks| hooks.as_object_mut())
  {
    hooks.remove("SessionStart");
    if hooks.is_empty() {
      value
        .as_object_mut()
        .expect("settings root is an object")
        .remove("hooks");
    }
  }
  true
}

struct AgentReport {
  agent: &'static str,
  key: &'static str,
  found: bool,
  skill: State,
  skill_path: String,
  hook: State,
  hook_path: String,
}

pub fn run(options: SkillOptions) -> Result<(), Box<dyn std::error::Error>> {
  match options.action.as_str() {
    "show" => {
      println!("{}", AGENT_GUIDE.trim_end_matches('\n'));
      Ok(())
    }
    "context" => {
      print_context();
      Ok(())
    }
    "setup" => setup(&options, InstallMode::Setup),
    "status" => setup(&options, InstallMode::Status),
    "remove" => setup(&options, InstallMode::Remove),
    other => Err(format!("unknown skill action: {other}").into()),
  }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InstallMode {
  Setup,
  Status,
  Remove,
}

fn print_context() {
  println!("You are running inside zmux.");
  for (key, label) in [
    (zmux::protocol::SESSION_ENV, "Session"),
    (zmux::protocol::WORKSPACE_ENV, "Workspace"),
    (zmux::protocol::TAB_ENV, "Tab"),
  ] {
    match std::env::var(key) {
      Ok(value) => println!("{label}: {value}"),
      Err(_) => println!("{label}: unknown"),
    }
  }
  println!("Run `zmux skill show` for the agent guide (CLI verbs, wait/capture loop, Lua API).");
}

fn setup(options: &SkillOptions, mode: InstallMode) -> Result<(), Box<dyn std::error::Error>> {
  let cwd = std::env::current_dir()?;
  let selected: Vec<&Agent> = AGENTS
    .iter()
    .filter(|agent| {
      options.agents.is_empty() || options.agents.iter().any(|name| name == agent.key)
    })
    .collect();
  let mut reports = Vec::new();
  for agent in selected {
    let found = agent_found(agent, options.project, &cwd);
    let dir = skill_dir(agent, options.project, &cwd).unwrap_or_default();
    let hook = hook_path(agent, options.project, &cwd);
    let mut report = AgentReport {
      agent: agent.name,
      key: agent.key,
      found,
      skill: skill_state(&dir),
      skill_path: dir.display().to_string(),
      hook: hook_state(&hook),
      hook_path: hook
        .as_ref()
        .map_or_else(String::new, |path| path.display().to_string()),
    };
    if mode == InstallMode::Setup && found {
      if report.skill == State::Foreign && !options.force {
        // Leave foreign skills alone.
      } else {
        if report.skill != State::Current && !options.dry_run {
          fs::create_dir_all(&dir)?;
          fs::write(dir.join("SKILL.md"), skill_content())?;
        }
        report.skill = State::Current;
        if let Some(path) = &hook {
          if agent.hook_file.is_some() {
            if !options.dry_run {
              install_hook(path)?;
            }
            report.hook = State::Current;
          }
        } else {
          report.hook = State::Unsupported;
        }
      }
    } else if mode == InstallMode::Remove && found {
      if report.skill == State::Current || options.force {
        if !options.dry_run {
          let _ = fs::remove_dir_all(&dir);
        }
        report.skill = State::Missing;
      }
      if let Some(path) = &hook {
        if !options.dry_run {
          remove_hook_file(path)?;
        }
        report.hook = State::Missing;
      }
    }
    reports.push(report);
  }

  if options.json {
    let values: Vec<serde_json::Value> = reports
      .iter()
      .map(|report| {
        serde_json::json!({
          "agent": report.key,
          "found": report.found,
          "skill": report.skill.as_str(),
          "skill_path": report.skill_path,
          "hook": report.hook.as_str(),
          "hook_path": report.hook_path,
        })
      })
      .collect();
    println!("{}", serde_json::to_string_pretty(&values)?);
    return Ok(());
  }
  for report in &reports {
    if !report.found {
      println!("{} (not found)", report.agent);
      continue;
    }
    println!("{}", report.agent);
    println!("  skill  {:<10} {}", report.skill.as_str(), report.skill_path);
    println!("  hook   {:<10} {}", report.hook.as_str(), report.hook_path);
  }
  match mode {
    InstallMode::Setup => {
      println!();
      println!("Start a new agent session inside zmux to use the skill.");
      println!("If the agent does not seem to know it is in zmux, check that the hook is");
      println!("approved (Codex: /hooks; Claude Code: trust the folder) and that the");
      println!("session started after setup ran.");
    }
    InstallMode::Status => println!("\nRun \"zmux skill setup\" to install or update the skill."),
    InstallMode::Remove => {}
  }
  Ok(())
}

fn install_hook(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
  let mut value = read_settings(path)?;
  if add_hook(&mut value) {
    write_settings(path, &value)?;
  }
  Ok(())
}

fn remove_hook_file(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
  if !path.exists() {
    return Ok(());
  }
  let mut value = read_settings(path)?;
  if remove_hook(&mut value) {
    write_settings(path, &value)?;
  }
  Ok(())
}

fn read_settings(path: &Path) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
  if !path.exists() {
    return Ok(serde_json::json!({}));
  }
  let text = fs::read_to_string(path)?;
  if text.trim().is_empty() {
    return Ok(serde_json::json!({}));
  }
  Ok(serde_json::from_str(&text)?)
}

fn write_settings(
  path: &Path,
  value: &serde_json::Value,
) -> Result<(), Box<dyn std::error::Error>> {
  if let Some(parent) = path.parent() {
    fs::create_dir_all(parent)?;
  }
  let mut text = serde_json::to_string_pretty(value)?;
  text.push('\n');
  fs::write(path, text)?;
  Ok(())
}

#[cfg(test)]
mod tests {
  use serde_json::json;

  use super::{
    add_hook,
    json_has_hook,
    remove_hook,
  };

  #[test]
  fn hook_add_and_remove_preserves_other_settings() {
    let mut value = json!({
      "theme": "dark",
      "hooks": {
        "SessionStart": [
          { "matcher": "", "hooks": [{ "type": "command", "command": "other-hook" }] }
        ]
      }
    });
    assert!(add_hook(&mut value));
    assert!(json_has_hook(&value));
    assert_eq!(value["theme"], "dark");
    // Adding again changes nothing.
    assert!(!add_hook(&mut value));
    assert!(remove_hook(&mut value));
    assert!(!json_has_hook(&value));
    assert_eq!(value["theme"], "dark");
    assert_eq!(value["hooks"]["SessionStart"][0]["hooks"][0]["command"], "other-hook");
  }

  #[test]
  fn hook_removal_drops_empty_containers() {
    let mut value = json!({});
    assert!(add_hook(&mut value));
    assert!(remove_hook(&mut value));
    assert_eq!(value, json!({}));
  }
}
