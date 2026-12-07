mod osc52;
mod system;

use std::io;

pub(crate) use osc52::*;
pub(crate) use system::*;

/// Where clipboard writes are delivered, selected by `opt.set_clipboard`.
///
/// Named after tmux's `set-clipboard` option, with one deliberate deviation:
/// `"off"` keeps zmux's historical local-system-clipboard behavior rather
/// than disabling clipboard writes entirely.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ClipboardMode {
  /// Local OS clipboard only (historical behavior).
  #[default]
  System,
  /// OSC 52 to the outer terminal only.
  Osc52,
  /// Both the local OS clipboard and OSC 52 to the outer terminal.
  Both,
}

impl ClipboardMode {
  /// Parses the `opt.set_clipboard` value.
  pub(crate) fn from_config(value: &str) -> Result<Self, String> {
    match value {
      "off" => Ok(Self::System),
      "external" => Ok(Self::Osc52),
      "on" => Ok(Self::Both),
      other => Err(format!("invalid set_clipboard '{other}'; expected 'on', 'external', or 'off'")),
    }
  }

  /// Whether writes are forwarded to the outer terminal as OSC 52.
  pub(crate) fn forwards_osc52(self) -> bool { matches!(self, Self::Osc52 | Self::Both) }
}

/// How application clipboard-read requests (OSC 52 queries) are answered,
/// selected by `opt.get_clipboard` (modeled on tmux's `get-clipboard`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum GetClipboardMode {
  /// Requests are ignored.
  Off,
  /// Answered from the cache of the last text zmux wrote, without querying
  /// the outer terminal.
  Buffer,
  /// Answered by querying the outer terminal (OSC 52 read), which may
  /// prompt in terminals that gate reads.
  Request,
  /// Query the outer terminal first; fall back to the cache on timeout or
  /// failure.
  #[default]
  Both,
}

impl GetClipboardMode {
  /// Parses the `opt.get_clipboard` value.
  pub(crate) fn from_config(value: &str) -> Result<Self, String> {
    match value {
      "off" => Ok(Self::Off),
      "buffer" => Ok(Self::Buffer),
      "request" => Ok(Self::Request),
      "both" => Ok(Self::Both),
      other => Err(format!(
        "invalid get_clipboard '{other}'; expected 'both', 'request', 'buffer', or 'off'"
      )),
    }
  }

  /// Whether clipboard reads are answered at all.
  pub(crate) fn enabled(self) -> bool { !matches!(self, Self::Off) }

  /// Whether reads query the outer terminal.
  pub(crate) fn allows_request(self) -> bool { matches!(self, Self::Request | Self::Both) }

  /// Whether reads may fall back to the last-written cache.
  pub(crate) fn allows_buffer(self) -> bool { matches!(self, Self::Buffer | Self::Both) }
}

/// Writes `text` according to `mode`.
///
/// `Both` succeeds when either destination succeeds, so a headless remote
/// host without a local clipboard still forwards successfully over SSH, and
/// a terminal that ignores OSC 52 still updates the local clipboard.
pub(crate) fn write_clipboard(mode: ClipboardMode, text: &str) -> io::Result<()> {
  match mode {
    ClipboardMode::System => SystemClipboard.write(text),
    ClipboardMode::Osc52 => Osc52Clipboard.write(text),
    ClipboardMode::Both => {
      let system = SystemClipboard.write(text);
      let osc52 = Osc52Clipboard.write(text);
      if system.is_ok() || osc52.is_ok() {
        Ok(())
      } else {
        system.and(osc52)
      }
    }
  }
}
