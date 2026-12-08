//! End-to-end agent loop: create a command Tab, wait for it, capture its
//! output and exit code, drive a shell Tab, and clean up.
//!
//! This is the executable spec for the agent-driving surface: the same
//! verbs an AI agent uses through `zmux tab ...` and headless Lua.
//! Unix-only because the command Tabs run `sh`.

use std::{
  process::{
    Command,
    Output,
  },
  sync::atomic::{
    AtomicUsize,
    Ordering,
  },
  time::Duration,
};

static NEXT_SOCKET: AtomicUsize = AtomicUsize::new(0);

fn socket_name() -> String {
  let sequence = NEXT_SOCKET.fetch_add(1, Ordering::Relaxed);
  format!("agent-loop-{}-{sequence}", std::process::id())
}

fn run(socket: &str, args: &[&str]) -> Output {
  let mut command = Command::new(env!("CARGO_BIN_EXE_zmux"));
  // `--socket` placement follows the CLI grammar: after `run` (options
  // precede the script source), before a `--` separator, else last.
  let split = if args.first() == Some(&"run") {
    1
  } else {
    args
      .iter()
      .position(|arg| *arg == "--")
      .unwrap_or(args.len())
  };
  command.args(&args[..split]);
  command.arg("--socket").arg(socket);
  command.args(&args[split..]);
  command.output().expect("run zmux")
}

fn run_ok(socket: &str, args: &[&str]) -> String {
  let output = run(socket, args);
  assert!(
    output.status.success(),
    "zmux {args:?} failed: {}",
    String::from_utf8_lossy(&output.stderr)
  );
  String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Captures a Tab repeatedly until `needle` appears (output is async).
fn capture_until(socket: &str, tab: &str, needle: &str) -> String {
  for _ in 0..100 {
    let output = run_ok(socket, &["tab", "capture", tab]);
    if output.contains(needle) {
      return output;
    }
    std::thread::sleep(Duration::from_millis(100));
  }
  panic!("timed out waiting for {needle:?} in Tab {tab} capture");
}

#[cfg(unix)]
#[test]
fn agent_loop_create_wait_capture_and_drive_tabs() {
  let socket = socket_name();

  // Start the Server and create a Session + Workspace via headless Lua.
  let setup = run_ok(&socket, &[
    "run",
    "--string",
    r#"
local session_id
cmd.session.create({
  name = "agent",
  workspace_name = "main",
  callback = function(id) session_id = id end,
})
local workspaces = cmd.workspace.list({ session = session_id })
print(workspaces[1].id)
"#,
  ]);
  let workspace = setup
    .trim()
    .lines()
    .last()
    .expect("workspace id")
    .to_owned();

  // Create a command Tab that prints and fails.
  let created = run_ok(&socket, &[
    "tab",
    "create",
    &workspace,
    "--name",
    "tests",
    "--json",
    "--",
    "sh",
    "-c",
    "echo hello-out; echo '--- FAIL: TestX'; exit 2",
  ]);
  let created: serde_json::Value = serde_json::from_str(&created).expect("created JSON");
  let tab = created["id"].as_str().expect("created id").to_owned();

  // Wait exits with the command's status.
  let wait = run(&socket, &["tab", "wait", &tab, "--for", "30s"]);
  assert_eq!(wait.status.code(), Some(2), "tab wait should exit 2");

  // The exited Tab is retained: capture its output after exit.
  let capture = run_ok(&socket, &["tab", "capture", &tab, "--trim"]);
  assert!(capture.contains("hello-out"), "capture: {capture}");
  assert!(capture.contains("--- FAIL: TestX"), "capture: {capture}");

  // Tab list reports the exit code.
  let listed = run_ok(&socket, &["tab", "list", &workspace, "--json"]);
  let listed: serde_json::Value = serde_json::from_str(&listed).expect("list JSON");
  let entry = listed
    .as_array()
    .expect("list array")
    .iter()
    .find(|entry| entry["id"].as_str() == Some(tab.as_str()))
    .expect("created Tab in list");
  assert_eq!(entry["exit_code"], 2);

  // Headless Lua wait + capture see the same retained Tab.
  let lua = run_ok(&socket, &[
    "run",
    "--string",
    r#"
local result = cmd.tab.wait({ id = args[1], workspace = args[2], timeout_ms = 5000 })
local capture = cmd.tab.capture({ id = args[1], trim = true })
print(result.exit_code)
print(capture.text:find("hello%-out") ~= nil)
"#,
    &tab,
    &workspace,
  ]);
  assert!(lua.contains("2\ntrue"), "Lua wait/capture: {lua}");

  // A shell Tab: send text with --submit, read it back, check identity env.
  let shell_created = run_ok(&socket, &["tab", "create", &workspace, "--json"]);
  let shell_created: serde_json::Value =
    serde_json::from_str(&shell_created).expect("shell created JSON");
  let shell_tab = shell_created["id"].as_str().expect("shell id").to_owned();
  run_ok(&socket, &["tab", "send", &shell_tab, "printf 'marker-%s\\n' \"$ZMUX_TAB\"", "--submit"]);
  let expected = format!("marker-{shell_tab}");
  let capture = capture_until(&socket, &shell_tab, &expected);
  assert!(capture.contains(&expected), "identity env in capture: {capture}");
  run_ok(&socket, &["tab", "send-key", &shell_tab, "ctrl+c"]);

  // Cleanup: remove both Tabs and stop the Server.
  run_ok(&socket, &["tab", "remove", &tab]);
  run_ok(&socket, &["tab", "remove", &shell_tab]);
  run_ok(&socket, &["server", "stop"]);
}
