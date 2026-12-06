//! The transport seam: how a [`super::ShellSession`] reads, writes, resizes
//! and closes the channel to its shell. [`super::PtyTransport`] is the local
//! pseudo-terminal; a remote shell (SSH, `vsh`) implements the same trait
//! and hands it to [`super::ShellSession::start`], and every `Shell.*` shard
//! then works on it unchanged.

use std::fmt;

/// What one [`ShellTransport::read_into`] call found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadOutcome {
  /// This many bytes were read into the buffer (more than zero).
  Data(usize),
  /// The channel ended: the shell exited, the connection dropped, or the
  /// transport was closed. The session's reader stops.
  Ended,
  /// Nothing to read right now (or a transient error). The reader sleeps
  /// [`ShellTransport::poll_interval_ms`] and reads again.
  Retry,
}

/// Why a write failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransportError {
  /// The channel is gone (the shell exited, the transport was closed).
  Closed,
  /// The caller's cancellation check returned true before all was written.
  Cancelled,
  /// Any other failure, as a message for the script.
  Other(String),
}

impl fmt::Display for TransportError {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    match self {
      TransportError::Closed => f.write_str("the shell's channel is closed"),
      TransportError::Cancelled => f.write_str("cancelled"),
      TransportError::Other(message) => f.write_str(message),
    }
  }
}

impl std::error::Error for TransportError {}

/// A channel to an interactive shell. Every method takes `&self`: the
/// session's reader thread calls [`ShellTransport::read_into`] while
/// operations write, resize and close from other threads.
///
/// Contract:
/// - `read_into` is called from one thread only (the session's reader). It
///   may block, but should return within about [`Self::poll_interval_ms`]
///   (or [`ReadOutcome::Ended`]) once [`ShellTransport::close`] was called,
///   so closing a session never waits long for its reader.
/// - `write_all` may wait for the channel to take the data, but in slices:
///   it returns [`TransportError::Cancelled`] within about one slice once
///   `cancelled()` returns true, and [`TransportError::Closed`] once
///   [`ShellTransport::close`] was called. A stalled channel (a shell that
///   reads no input) never pins the caller. Callers serialize writes
///   ([`super::ShellSession`] does).
/// - `close` is idempotent and ends the shell (kills the process, closes
///   the channel). It must not wait unboundedly, and must not wait for an
///   in-flight `write_all` or `read_into` to return.
pub trait ShellTransport: Send + Sync {
  /// Reads what is available into `buf`.
  fn read_into(&self, buf: &mut [u8]) -> ReadOutcome;

  /// Writes all of `data`, giving up when `cancelled()` returns true (it
  /// is polled between slices) or the transport is closed.
  fn write_all(&self, data: &[u8], cancelled: &dyn Fn() -> bool) -> Result<(), TransportError>;

  /// Sets the terminal size.
  fn resize(&self, rows: u16, cols: u16) -> Result<(), String>;

  /// Ends the shell and the channel. Idempotent.
  fn close(&self);

  /// How long the reader sleeps after [`ReadOutcome::Retry`]. A transport
  /// whose `read_into` already waits (polls with a timeout) returns 0.
  fn poll_interval_ms(&self) -> u64 {
    50
  }

  /// The shell's exit status, once it has exited and the transport knows
  /// it. `None` while it runs, or when the transport cannot tell.
  fn exit_code(&self) -> Option<i64> {
    None
  }
}
