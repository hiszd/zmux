use std::{
  fs::{
    self,
    OpenOptions,
  },
  io,
  path::{
    Path,
    PathBuf,
  },
  sync::Arc,
  time::{
    Duration,
    Instant,
  },
};

use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::{
  Layer,
  filter::filter_fn,
  fmt::writer::BoxMakeWriter,
  layer::SubscriberExt,
  util::SubscriberInitExt,
};

#[derive(Clone, Copy)]
#[allow(dead_code)] // Platform variants are selected only on their respective targets.
enum LogPlatform {
  Unix,
  MacOs,
  Windows,
  Other,
}

/// Keeps asynchronous log writers alive for the lifetime of the application.
pub struct LoggingGuards {
  _normal: WorkerGuard,
  _trace: Option<WorkerGuard>,
}

#[derive(Clone)]
pub struct Trace {
  started: Arc<Instant>,
}

impl Trace {
  pub fn init_from_environment() -> io::Result<LoggingGuards> {
    let normal_path = std::env::var_os("ZMUX_LOG")
      .map(PathBuf::from)
      .unwrap_or_else(default_normal_log_path);
    let normal_file = open_log_file(&normal_path)?;
    let (normal_writer, normal_guard) = tracing_appender::non_blocking(normal_file);

    let (trace_writer, trace_guard, trace_open_error) = if std::env::var_os("ZMUX_TRACE").is_some()
    {
      let trace_path = std::env::var_os("ZMUX_TRACE_LOG")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
          normal_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("zmux-trace.log")
        });
      match open_log_file(&trace_path) {
        Ok(file) => {
          let (writer, guard) = tracing_appender::non_blocking(file);
          (BoxMakeWriter::new(writer), Some(guard), None)
        }
        Err(error) => (BoxMakeWriter::new(io::sink), None, Some((trace_path, error))),
      }
    } else {
      (BoxMakeWriter::new(io::sink), None, None)
    };

    let subscriber = logging_subscriber(BoxMakeWriter::new(normal_writer), trace_writer);
    subscriber.try_init().map_err(io::Error::other)?;
    if let Some((path, error)) = trace_open_error {
      tracing::warn!(
        target: "zmux::operation",
        path = %path.display(),
        error = ?error,
        "could not initialize optional trace log"
      );
    }

    Ok(LoggingGuards {
      _normal: normal_guard,
      _trace: trace_guard,
    })
  }

  pub fn from_environment() -> Self {
    Self {
      started: Arc::new(Instant::now()),
    }
  }

  /// Logs a normal operating event to the always-on application log.
  pub fn operation(&self, context: &str, message: &str) {
    tracing::info!(
      target: "zmux::operation",
      pid = std::process::id(),
      elapsed = ?self.started.elapsed(),
      context = %context,
      message = ?message,
      "operation"
    );
  }

  pub fn mark(&self, label: &str) {
    tracing::info!(
      target: "zmux::trace",
      pid = std::process::id(),
      elapsed = ?self.started.elapsed(),
      event = %label,
      "trace"
    );
  }

  pub fn duration(&self, label: &str, duration: Duration, detail: &str) {
    tracing::info!(
      target: "zmux::trace",
      pid = std::process::id(),
      elapsed = ?self.started.elapsed(),
      event = %label,
      duration = ?duration,
      detail = %detail,
      "trace"
    );
  }

  pub fn error(&self, context: &str, error: &dyn std::error::Error) {
    tracing::error!(
      target: "zmux::operation",
      pid = std::process::id(),
      elapsed = ?self.started.elapsed(),
      context = %context,
      error = ?error,
      "application error"
    );
  }
}

fn logging_subscriber(
  normal_writer: BoxMakeWriter,
  trace_writer: BoxMakeWriter,
) -> impl tracing::Subscriber + Send + Sync {
  let normal_layer = tracing_subscriber::fmt::layer()
    .with_writer(normal_writer)
    .with_ansi(false)
    .with_target(true)
    .with_thread_names(true)
    .with_filter(filter_fn(|metadata| metadata.target() == "zmux::operation"));
  let trace_layer = tracing_subscriber::fmt::layer()
    .with_writer(trace_writer)
    .with_ansi(false)
    .with_target(true)
    .with_thread_names(true)
    .with_filter(filter_fn(|metadata| {
      matches!(metadata.target(), "zmux::trace" | "zmux::operation")
    }));
  tracing_subscriber::registry()
    .with(normal_layer)
    .with(trace_layer)
}

fn open_log_file(path: &Path) -> io::Result<std::fs::File> {
  if let Some(parent) = path
    .parent()
    .filter(|parent| !parent.as_os_str().is_empty())
  {
    fs::create_dir_all(parent)?;
  }
  let mut options = OpenOptions::new();
  options.create(true).append(true);
  #[cfg(unix)]
  {
    use std::os::unix::fs::OpenOptionsExt;

    options.mode(0o600);
  }
  options.open(path)
}

fn default_normal_log_path() -> PathBuf {
  let home = std::env::var_os("HOME")
    .or_else(|| std::env::var_os("USERPROFILE"))
    .map(PathBuf::from);
  let xdg_state_home = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from);
  let local_app_data = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
  #[cfg(target_os = "windows")]
  let platform = LogPlatform::Windows;
  #[cfg(target_os = "macos")]
  let platform = LogPlatform::MacOs;
  #[cfg(all(unix, not(target_os = "macos")))]
  let platform = LogPlatform::Unix;
  #[cfg(not(any(unix, target_os = "windows")))]
  let platform = LogPlatform::Other;
  log_directory_for(
    platform,
    xdg_state_home.as_deref(),
    home.as_deref(),
    local_app_data.as_deref(),
    &std::env::temp_dir(),
  )
  .join("zmux.log")
}

fn log_directory_for(
  platform: LogPlatform,
  xdg_state_home: Option<&Path>,
  home: Option<&Path>,
  local_app_data: Option<&Path>,
  temporary_directory: &Path,
) -> PathBuf {
  match platform {
    LogPlatform::Unix => xdg_state_home
      .filter(|path| path.is_absolute())
      .map(|path| path.join("zmux"))
      .or_else(|| home.map(|path| path.join(".local/state/zmux")))
      .unwrap_or_else(|| temporary_directory.join("zmux")),
    LogPlatform::MacOs => home
      .map(|path| path.join("Library/Logs/zmux"))
      .unwrap_or_else(|| temporary_directory.join("zmux")),
    LogPlatform::Windows => local_app_data
      .map(|path| path.join("zmux/logs"))
      .or_else(|| home.map(|path| path.join("AppData/Local/zmux/logs")))
      .unwrap_or_else(|| temporary_directory.join("zmux")),
    LogPlatform::Other => temporary_directory.join("zmux"),
  }
}

#[cfg(test)]
mod tests {
  use std::time::SystemTime;

  use super::*;

  // Developer approved: do not remove.
  #[test]
  fn error_records_context_and_details_through_tracing() {
    let unique = SystemTime::now()
      .duration_since(std::time::UNIX_EPOCH)
      .expect("system clock after Unix epoch")
      .as_nanos();
    let path =
      std::env::temp_dir().join(format!("zmux-trace-test-{}-{unique}.log", std::process::id()));
    let file = OpenOptions::new()
      .create_new(true)
      .write(true)
      .open(&path)
      .expect("create trace file");
    let subscriber = tracing_subscriber::fmt()
      .with_writer(file)
      .with_ansi(false)
      .finish();
    let trace = Trace::from_environment();
    let error = std::io::Error::other("StackError");

    tracing::subscriber::with_default(subscriber, || {
      trace.mark("test-event");
      trace.duration("test-duration", Duration::from_millis(25), "request_id=3");
      trace.error("client.event_loop", &error);
    });

    let contents = std::fs::read_to_string(&path).expect("read trace file");
    std::fs::remove_file(path).expect("remove trace file");
    assert!(contents.contains("event=test-event"));
    assert!(contents.contains("event=test-duration"));
    assert!(contents.contains("request_id=3"));
    assert!(contents.contains("context=client.event_loop"));
    assert!(contents.contains("StackError"));
  }

  #[test]
  fn normal_log_keeps_operations_and_errors_separate_from_optional_trace_events() {
    let unique = SystemTime::now()
      .duration_since(std::time::UNIX_EPOCH)
      .expect("system clock after Unix epoch")
      .as_nanos();
    let root =
      std::env::temp_dir().join(format!("zmux-logging-test-{}-{unique}", std::process::id()));
    fs::create_dir_all(&root).expect("create log test directory");
    let normal_path = root.join("zmux.log");
    let trace_path = root.join("zmux-trace.log");
    let normal_file = OpenOptions::new()
      .create_new(true)
      .write(true)
      .open(&normal_path)
      .expect("create normal log");
    let trace_file = OpenOptions::new()
      .create_new(true)
      .write(true)
      .open(&trace_path)
      .expect("create trace log");
    let subscriber =
      logging_subscriber(BoxMakeWriter::new(normal_file), BoxMakeWriter::new(trace_file));
    let trace = Trace::from_environment();
    let error = std::io::Error::other("recoverable failure");

    tracing::subscriber::with_default(subscriber, || {
      trace.operation("server", "started");
      trace.mark("input-byte-received");
      trace.error("server.request", &error);
    });

    let normal_log = fs::read_to_string(&normal_path).expect("read normal log");
    let trace_log = fs::read_to_string(&trace_path).expect("read trace log");
    assert!(normal_log.contains("started"), "normal log: {normal_log:?}");
    assert!(normal_log.contains("recoverable failure"));
    assert!(!normal_log.contains("input-byte-received"));
    assert!(trace_log.contains("started"));
    assert!(trace_log.contains("recoverable failure"));
    assert!(trace_log.contains("input-byte-received"));
    fs::remove_dir_all(root).expect("remove log test directory");
  }

  #[test]
  fn normal_log_directory_uses_platform_state_locations() {
    let home = Path::new("/home/test");
    let temporary = Path::new("/tmp");
    // Unix-style paths are only absolute (and so only meaningful) on Unix.
    #[cfg(unix)]
    {
      assert_eq!(
        log_directory_for(
          LogPlatform::Unix,
          Some(Path::new("/tmp/state")),
          Some(home),
          None,
          temporary,
        ),
        PathBuf::from("/tmp/state/zmux"),
      );
      assert_eq!(
        log_directory_for(LogPlatform::Unix, None, Some(home), None, temporary),
        PathBuf::from("/home/test/.local/state/zmux"),
      );
    }
    #[cfg(target_os = "macos")]
    {
      assert_eq!(
        log_directory_for(LogPlatform::MacOs, None, Some(home), None, temporary),
        PathBuf::from("/home/test/Library/Logs/zmux"),
      );
    }
    assert_eq!(
      log_directory_for(
        LogPlatform::Windows,
        None,
        Some(home),
        Some(Path::new("C:/Local")),
        temporary,
      ),
      PathBuf::from("C:/Local/zmux/logs"),
    );
  }
}
