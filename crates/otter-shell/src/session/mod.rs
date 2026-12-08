//! Persistent interactive PTY shell sessions (`Shell.*`).
//!
//! `Shell.Open` starts a shell on a pseudo-terminal and outputs a
//! `Shell.Session` object; `Shell.Exec` runs a command line in it and
//! outputs `{exit-code output state}`, keeping the shell's state (directory,
//! variables, jobs) between calls; `Shell.Send` answers a command that waits
//! for input; `Shell.WaitFor`, `Shell.Read` and `Shell.Write` work on the
//! raw stream; `Shell.Resize`, `Shell.IsAlive` and `Shell.Close` manage the
//! session. Native only.
//!
//! The protocol (prompt marker, exit-status probe, event-driven waiting) is
//! [`ShellSession`]'s; the channel is a [`ShellTransport`], so a remote shell (SSH,
//! `vsh`) plugs in by implementing it and calling [`ShellSession::start`].
//! [`PtyTransport`] is the local one.
//!
//! Differences from 1.x (`shell-common`, `localshell`):
//! - waiting is event-driven: the reader notifies a condition variable on
//!   every chunk, so a command returns as soon as its prompt is back (1.x
//!   slept 200-500 ms around every command and probe);
//! - the exit status is read with a probe typed after the prompt is back
//!   (`printf ... "$?"`), the same on bash, dash, zsh and POSIX `sh`; 1.x
//!   typed `echo $?` and parsed lines that looked like numbers;
//! - terminal echo, canonical input and line editing are turned off at
//!   start (signals stay on), so the output holds no echoed input and a
//!   command line of any length runs whole; the marker cannot match the
//!   line that sets it; a prefix a script adds to the prompt is learnt and
//!   cut from the output;
//! - `Shell.Exec` takes one command line (a line break is refused rather
//!   than racing the status probe); `Shell.Send` to a command that has
//!   meanwhile completed types nothing and reports its completion;
//! - the buffer is addressed by absolute offsets, so truncating it never
//!   shifts what an operation reads, and never splits a character;
//! - closing never hangs: on Unix reads and writes wait on the terminal
//!   with `poll` in slices (the terminal is non-blocking) and see the close
//!   or the cancellation, the shell's process group is hung up then killed,
//!   and the child reaped with a bounded wait; dropping a session never
//!   blocks (the teardown runs on the blocking pool, tracked by
//!   `otter_shell::wait_for_cleanup`);
//! - a shell that exited is seen gone even while a job it left holds the
//!   terminal open (the transport's exit status is consulted);
//! - commands and raw writes on one session are serialized; cancelling an
//!   `Exec` interrupts its command;
//! - shells start without startup files by default (bash `--norc
//!   --noprofile`, zsh `-f`) with `TERM=dumb` and `PAGER=cat`, so user
//!   prompt themes, plugins and pagers cannot break or stall a session.

mod ansi;
#[cfg(not(any(
  target_os = "ios",
  target_os = "tvos",
  target_os = "visionos",
  target_os = "watchos"
)))]
mod pty;
mod shards;
mod shell;
mod transport;

#[cfg(not(any(
  target_os = "ios",
  target_os = "tvos",
  target_os = "visionos",
  target_os = "watchos"
)))]
pub use pty::{PtyCommand, PtyTransport};
pub use shards::{
  CLOSE, Close, EXEC, Exec, IS_ALIVE, IsAlive, OPEN, Open, READ, RESIZE, Read, Resize, SEND,
  SendInput, Talk, WAIT_FOR, WRITE, WaitFor, Write,
};
pub use shell::{
  DEFAULT_BUFFER_LIMIT, Dialect, Reply, ReplyState, ShellSession, Timing, WaitResult,
};
pub use transport::{ReadOutcome, ShellTransport, TransportError};

/// The object a `Shell.Open` outputs.
pub static SESSION: otter_core::object::ObjectType =
  otter_core::object::ObjectType::new("Shell.Session");

/// The object types this module adds to a catalog.
pub static OBJECTS: &[&otter_core::object::ObjectType] = &[&SESSION];

/// The `Shell.*` shards.
pub static CATALOG: &[&otter_core::ShardType] = &[
  &OPEN, &EXEC, &SEND, &WAIT_FOR, &READ, &WRITE, &RESIZE, &IS_ALIVE, &CLOSE,
];

/// Plain text from terminal output: escape sequences stripped, carriage
/// returns and backspaces applied.
pub fn plain_text(bytes: &[u8]) -> String {
  ansi::plain_text(bytes)
}
