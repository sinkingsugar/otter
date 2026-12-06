//! [`ShellSession`]: a persistent interactive shell over any
//! [`ShellTransport`], and its protocol.
//!
//! **Output.** A reader thread appends everything the shell prints to a
//! bounded buffer ([`DEFAULT_BUFFER_LIMIT`]; the oldest output goes first,
//! cut at a line or UTF-8 boundary) addressed by absolute byte offsets, and
//! notifies a condition variable on every chunk and at the end. Operations
//! wait on it in short slices: they wake as soon as output arrives and still
//! notice cancellation within a slice. Nothing sleeps a fixed time.
//!
//! **Prompt and exit code.** At start the session sets the prompt to a
//! marker unique to the session (`__OTTER_P_<id>__`; the command that sets
//! it splits the text with quotes, so its echo never matches), empties the
//! continuation prompt and prompt hooks, turns line editing, terminal echo
//! and canonical input off (`stty -echo -icanon`: a command line longer than
//! the terminal's line buffer, 1024 or 4096 bytes, would otherwise be cut;
//! signals stay on, so Ctrl-C interrupts) and keeps history out of the
//! user's file. A command is complete when the marker shows after it was
//! typed. The session then types a probe that prints the status (`printf
//! '__OTTER_RC_<id>_%d__\n' "$?"` on POSIX shells, `%ERRORLEVEL%` in
//! `cmd.exe`, `$?`/`$LASTEXITCODE` in PowerShell): it is typed only once the
//! prompt is back, so a command that reads its input never consumes it, and
//! it works the same on bash, dash, zsh and any POSIX `sh` (dash does not
//! expand `$?` in `PS1`, so the prompt cannot carry it). The probe costs one
//! round trip. Whatever the prompt prints before the marker (a prefix a
//! script added to `PS1`) is learnt from the line after the probe and cut
//! from the output.
//!
//! **Input.** `exec` types one command line at the prompt; when the
//! previous command has not finished (it was left waiting for input or
//! timed out) it is interrupted with Ctrl-C first. `send` types into
//! whatever runs; when the command it answers has already finished, it
//! types nothing and reports that command's completion. Both wait for the
//! prompt (`completed`), for output to go quiet (`interactive`: the command
//! waits for input, or runs silently; never once the prompt was seen), or
//! for the timeout. Operations that type (`exec`, `send`, `write`) are
//! serialized per session; while one runs, `read` and `wait_for` see only
//! the output before it, so protocol traffic never reaches them.
//!
//! **Exit.** The shell is known to have exited when the channel ends, or
//! when the transport reports its exit status (a background job may keep
//! the terminal open after the shell is gone); then waits end.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use otter_core::object::{Object, ObjectType};

use super::ansi;
use super::transport::{ReadOutcome, ShellTransport, TransportError};
use crate::common::{CleanupGuard, checked_deadline};

/// How much output a session keeps by default (256 KiB).
pub const DEFAULT_BUFFER_LIMIT: usize = 256 * 1024;
/// The longest a waiting operation sleeps before it looks at cancellation.
const SLICE: Duration = Duration::from_millis(25);
/// How long an interrupted command gets to give the prompt back.
const INTERRUPT_WAIT: Duration = Duration::from_secs(3);
/// How long writing Ctrl-C may take before it is given up.
const INTERRUPT_WRITE: Duration = Duration::from_millis(250);
/// Quiet after a line that looks like a question (`Name? `, `Password:`)
/// before it is reported as waiting for input.
const QUESTION_QUIET: Duration = Duration::from_millis(400);
/// After the shell exited, quiet output for this long means the reader has
/// all it printed.
const EXIT_SETTLE: Duration = Duration::from_millis(100);
/// How long a probe typed after the prompt came back may still take when
/// the timeout passes meanwhile (the command itself has completed).
const PROBE_GRACE: Duration = Duration::from_secs(1);
/// How long closing waits for the reader thread before leaving it.
const READER_JOIN_WAIT: Duration = Duration::from_secs(2);
/// What replaces output the buffer no longer holds.
const TRUNCATED: &str = "[... output truncated ...]\n";
const CTRL_C: &[u8] = b"\x03";
/// Why `exec` refuses a line break.
pub(crate) const ONE_LINE: &str = "Shell.Exec runs one command line; join statements with '; ' or '&&', or call Shell.Exec per line";

/// The kind of shell a session talks to: how to set its prompt and read an
/// exit status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialect {
  Bash,
  Zsh,
  /// Any other POSIX shell: `sh`, `dash`, `ash`, `ksh`.
  Posix,
  Cmd,
  PowerShell,
}

impl Dialect {
  /// The dialect of a shell by its program name (`/usr/bin/zsh`,
  /// `cmd.exe`); POSIX when the name is not known.
  pub fn of_shell(program: &str) -> Dialect {
    let base = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let name = base.to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    match name {
      "bash" => Dialect::Bash,
      "zsh" => Dialect::Zsh,
      "cmd" => Dialect::Cmd,
      "pwsh" | "powershell" => Dialect::PowerShell,
      _ => Dialect::Posix,
    }
  }

  /// The arguments a shell of this dialect starts with when the script
  /// gives none: no startup files (a user's prompt themes and plugins would
  /// fight the marker and slow every start).
  pub fn default_args(self) -> &'static [&'static str] {
    match self {
      Dialect::Bash => &["--norc", "--noprofile"],
      Dialect::Zsh => &["-f"],
      Dialect::PowerShell => &["-NoLogo", "-NoProfile"],
      Dialect::Posix | Dialect::Cmd => &[],
    }
  }

  /// The Enter key.
  pub fn enter(self) -> &'static [u8] {
    match self {
      Dialect::Cmd | Dialect::PowerShell => b"\r",
      _ => b"\n",
    }
  }

  /// Whether the session turns the terminal's echo off at start (`stty`),
  /// so output holds no echo of typed input.
  pub fn echo_off(self) -> bool {
    matches!(self, Dialect::Bash | Dialect::Zsh | Dialect::Posix)
  }

  /// The line that sets the marker prompt (and quiets the shell).
  fn init(self, id: &str) -> String {
    match self {
      Dialect::Cmd => {
        format!("set __OTR_A=__OTTER_\rset __OTR_B=P_{id}__\rprompt %__OTR_A%%__OTR_B%")
      }
      Dialect::PowerShell => format!("function prompt {{ '__OTTER_' + 'P_{id}__' }}"),
      _ => {
        let prefix = match self {
          Dialect::Bash => "PS0=''; ",
          Dialect::Zsh => {
            "unsetopt zle prompt_cr prompt_sp prompt_subst 2>/dev/null; RPROMPT=''; RPS1=''; RPS2=''; PROMPT_EOL_MARK=''; "
          }
          _ => "",
        };
        // Echo and canonical input off (a long line is then read as it
        // comes, not cut at the line buffer's size), signals kept on (`isig`
        // is untouched: Ctrl-C still interrupts). Line editing off last
        // (`/bin/sh` may be bash with readline; a shell without the options
        // may abandon the rest of the line on the error).
        format!(
          "{prefix}stty -echo -icanon min 1 time 0 2>/dev/null; PS1='__OTTER_''P_{id}__'; PS2=''; PS4='+ '; unset PROMPT_COMMAND HISTFILE; set +o emacs +o vi 2>/dev/null"
        )
      }
    }
  }

  /// The line that prints the last command's exit status.
  fn probe(self, id: &str) -> String {
    match self {
      Dialect::Cmd => format!("echo __OTTER_R^C_{id}_%ERRORLEVEL%__"),
      // `$?` first: whether the last command (a cmdlet or a native program)
      // succeeded; `$LASTEXITCODE` only for a failed native program. It is
      // reset after each probe, so a cmdlet failing after an earlier failed
      // native program reports 1, not that program's stale code.
      Dialect::PowerShell => format!(
        "$__otr_ok = $?; $__otr_rc = $LASTEXITCODE; $__otr_r = $(if ($__otr_ok) {{ 0 }} elseif ($__otr_rc) {{ $__otr_rc }} else {{ 1 }}); $global:LASTEXITCODE = 0; '__OTTER_R' + 'C_{id}_' + $__otr_r + '__'"
      ),
      _ => format!("printf '__OTTER_R''C_{id}_%d__\\n' \"$?\""),
    }
  }
}

/// How a command's wait ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplyState {
  /// The prompt came back; the exit code is the command's.
  Completed,
  /// Output went quiet before the prompt came back: the command waits for
  /// input (answer with `send`), or runs silently.
  Interactive,
  /// The timeout passed first; the command still runs.
  Timeout,
}

impl ReplyState {
  pub fn name(self) -> &'static str {
    match self {
      ReplyState::Completed => "completed",
      ReplyState::Interactive => "interactive",
      ReplyState::Timeout => "timeout",
    }
  }
}

/// What `exec` and `send` give back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
  pub state: ReplyState,
  /// The command's exit status when completed, else -1.
  pub exit_code: i64,
  pub output: String,
}

/// How long `exec` and `send` wait.
#[derive(Clone, Copy, Debug)]
pub struct Timing {
  /// The longest to wait for the prompt.
  pub timeout: Duration,
  /// Quiet output for this long means the command waits for input.
  pub quiet: Duration,
}

/// What `wait_for` found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaitResult {
  pub matched: bool,
  pub output: String,
}

/// The output buffer: the last `limit` bytes, by absolute offset.
struct Buffer {
  data: Vec<u8>,
  /// The offset of `data[0]` in everything the shell printed.
  start: u64,
  limit: usize,
}

impl Buffer {
  fn end(&self) -> u64 {
    self.start + self.data.len() as u64
  }

  fn push(&mut self, bytes: &[u8]) {
    self.data.extend_from_slice(bytes);
    let len = self.data.len();
    if len <= self.limit {
      return;
    }
    // Keep three quarters, so trimming is not paid on every chunk.
    let keep = (self.limit - self.limit / 4).max(1);
    let mut cut = len - keep;
    // Prefer to start at a line; else at a character.
    let window = (cut + (keep / 2).min(4096)).min(len);
    if let Some(nl) = self.data[cut..window].iter().position(|&c| c == b'\n') {
      cut += nl + 1;
    } else {
      while cut < len && self.data[cut] & 0xc0 == 0x80 {
        cut += 1;
      }
    }
    self.data.drain(..cut);
    self.start += cut as u64;
  }

  /// The index in `data` of offset `at`, clamped to what is held.
  fn index(&self, at: u64) -> usize {
    usize::try_from(at.saturating_sub(self.start))
      .unwrap_or(usize::MAX)
      .min(self.data.len())
  }

  /// The bytes from offset `from`, and whether output before them (after
  /// `from`) was dropped.
  fn since(&self, from: u64) -> (&[u8], bool) {
    (&self.data[self.index(from)..], from < self.start)
  }

  /// The bytes from offset `from` up to offset `to`, and whether output
  /// after `from` was dropped.
  fn between(&self, from: u64, to: u64) -> (&[u8], bool) {
    let (a, b) = (self.index(from), self.index(to));
    (&self.data[a..b.max(a)], from < self.start)
  }
}

struct State {
  buf: Buffer,
  /// The shell is gone: the channel ended, the session closed, or the
  /// shell's exit was seen.
  ended: bool,
  /// An `exec`, `send` or `write` holds the session's command lock.
  busy: bool,
  /// While the last command typed may still run (it was not seen to
  /// complete): the offset its output starts at. `None` at the prompt.
  pending_from: Option<u64>,
  /// While an `exec` or `send` waits: where the output it reports starts.
  /// `read` and `wait_for` see only the output before it.
  busy_from: Option<u64>,
  /// Where `read` and `wait_for` continue.
  read_pos: u64,
}

impl State {
  /// The end of the output `read` and `wait_for` may see.
  fn visible_end(&self) -> u64 {
    self.busy_from.unwrap_or(self.buf.end()).max(self.read_pos)
  }
}

struct Shared {
  state: Mutex<State>,
  cond: Condvar,
  closed: AtomicBool,
}

impl Shared {
  fn lock(&self) -> MutexGuard<'_, State> {
    self.state.lock().unwrap_or_else(|e| e.into_inner())
  }

  /// Waits for a change, at most one slice and not past `until`.
  fn wait<'a>(&self, guard: MutexGuard<'a, State>, until: Instant) -> MutexGuard<'a, State> {
    let left = until.saturating_duration_since(Instant::now()).min(SLICE);
    if left.is_zero() {
      return guard;
    }
    self
      .cond
      .wait_timeout(guard, left)
      .unwrap_or_else(|e| e.into_inner())
      .0
  }

  fn mark_ended(&self) {
    self.lock().ended = true;
    self.cond.notify_all();
  }
}

/// Releases the session's command lock.
struct Busy<'a>(&'a Shared);

impl Drop for Busy<'_> {
  fn drop(&mut self) {
    {
      let mut st = self.0.lock();
      st.busy = false;
      st.busy_from = None;
    }
    self.0.cond.notify_all();
  }
}

/// Tells when the shell is gone though the channel still runs: the
/// transport reports an exit status (asked outside the state lock), and the
/// reader has had `EXIT_SETTLE` of quiet to take what it printed last.
struct ExitWatch {
  exited_at: Option<Instant>,
  seen_end: u64,
  changed: Instant,
}

impl ExitWatch {
  fn new() -> ExitWatch {
    ExitWatch {
      exited_at: None,
      seen_end: 0,
      changed: Instant::now(),
    }
  }

  /// Asks the transport; call without the state lock.
  fn poll(&mut self, transport: &dyn ShellTransport) {
    if self.exited_at.is_none() && transport.exit_code().is_some() {
      self.exited_at = Some(Instant::now());
    }
  }

  /// Whether the shell is gone, given the buffer's end now; marks the
  /// state ended when it is.
  fn gone(&mut self, st: &mut State) -> bool {
    let end = st.buf.end();
    if end != self.seen_end {
      self.seen_end = end;
      self.changed = Instant::now();
    }
    if !st.ended
      && self
        .exited_at
        .is_some_and(|t| t.elapsed() >= EXIT_SETTLE && self.changed.elapsed() >= EXIT_SETTLE)
    {
      st.ended = true;
    }
    st.ended
  }
}

/// A persistent interactive shell: what `Shell.Open` outputs, as the
/// `Shell.Session` object. Shared between threads (`Send + Sync`); closed
/// by [`ShellSession::close`] or when dropped (dropping never blocks: the
/// teardown runs on the shared runtime's blocking pool).
pub struct ShellSession {
  shared: Arc<Shared>,
  transport: Arc<dyn ShellTransport>,
  dialect: Dialect,
  marker: Vec<u8>,
  rc_prefix: Vec<u8>,
  /// The probe line, without Enter.
  probe: Vec<u8>,
  /// The terminal does not echo typed input (no echoed line to drop).
  echo_off: bool,
  reader: Mutex<Option<JoinHandle<()>>>,
}

impl Object for ShellSession {
  fn object_type(&self) -> &'static ObjectType {
    &super::SESSION
  }
}

fn session_id() -> String {
  static NEXT: AtomicU64 = AtomicU64::new(1);
  let nanos = std::time::SystemTime::now()
    .duration_since(std::time::UNIX_EPOCH)
    .map(|d| d.subsec_nanos())
    .unwrap_or(0);
  format!(
    "{:x}x{:x}x{:x}",
    std::process::id(),
    NEXT.fetch_add(1, Ordering::Relaxed),
    nanos
  )
}

fn reader_loop(transport: Arc<dyn ShellTransport>, shared: Arc<Shared>) {
  let mut chunk = vec![0u8; 8192];
  let pause = Duration::from_millis(transport.poll_interval_ms());
  loop {
    if shared.closed.load(Ordering::Acquire) {
      break;
    }
    match transport.read_into(&mut chunk) {
      ReadOutcome::Data(n) if n > 0 => {
        shared.lock().buf.push(&chunk[..n.min(chunk.len())]);
        shared.cond.notify_all();
      }
      ReadOutcome::Data(_) | ReadOutcome::Ended => break,
      ReadOutcome::Retry => {
        if !pause.is_zero() {
          std::thread::sleep(pause);
        }
      }
    }
  }
  shared.mark_ended();
}

/// Waits a bounded time for the reader thread, then joins it; a reader
/// that does not end (a transport breaking its contract) is left to end on
/// its own (it holds only the transport and the buffer).
fn join_reader(handle: Option<JoinHandle<()>>) {
  let Some(handle) = handle else {
    return;
  };
  let deadline = Instant::now() + READER_JOIN_WAIT;
  while !handle.is_finished() && Instant::now() < deadline {
    std::thread::sleep(Duration::from_millis(2));
  }
  if handle.is_finished() {
    let _ = handle.join();
  }
}

impl ShellSession {
  /// Starts a session on `transport`: the reader thread, then the marker
  /// prompt, waiting up to `timeout` for it (`cancelled` is polled while
  /// waiting). On failure the transport is closed.
  pub fn start(
    transport: Arc<dyn ShellTransport>,
    dialect: Dialect,
    timeout: Duration,
    buffer_limit: usize,
    cancelled: &dyn Fn() -> bool,
  ) -> Result<ShellSession, String> {
    let deadline = match checked_deadline(timeout, "timeout") {
      Ok(deadline) => deadline,
      Err(e) => {
        transport.close();
        return Err(e);
      }
    };
    let id = session_id();
    let shared = Arc::new(Shared {
      state: Mutex::new(State {
        buf: Buffer {
          data: Vec::new(),
          start: 0,
          limit: buffer_limit.max(1),
        },
        ended: false,
        busy: false,
        pending_from: None,
        busy_from: None,
        read_pos: 0,
      }),
      cond: Condvar::new(),
      closed: AtomicBool::new(false),
    });
    let reader = {
      let transport = Arc::clone(&transport);
      let shared = Arc::clone(&shared);
      std::thread::Builder::new()
        .name("otter-shell-reader".into())
        .spawn(move || reader_loop(transport, shared))
    };
    let reader = match reader {
      Ok(handle) => handle,
      Err(e) => {
        transport.close();
        return Err(format!("cannot start the reader thread: {e}"));
      }
    };
    let session = ShellSession {
      shared,
      transport,
      dialect,
      marker: format!("__OTTER_P_{id}__").into_bytes(),
      rc_prefix: format!("__OTTER_RC_{id}_").into_bytes(),
      probe: dialect.probe(&id).into_bytes(),
      echo_off: dialect.echo_off(),
      reader: Mutex::new(Some(reader)),
    };
    match session.first_prompt(&id, timeout, deadline, cancelled) {
      Ok(()) => Ok(session),
      Err(e) => {
        // On the caller's (blocking) thread: the failure is final.
        session.close();
        Err(e)
      }
    }
  }

  fn first_prompt(
    &self,
    id: &str,
    timeout: Duration,
    deadline: Instant,
    cancelled: &dyn Fn() -> bool,
  ) -> Result<(), String> {
    let mut init = self.dialect.init(id).into_bytes();
    init.extend_from_slice(self.dialect.enter());
    if !self.write_until(&init, deadline, cancelled)? {
      return Err(format!(
        "the shell did not take its setup line within {timeout:?}"
      ));
    }
    let mut st = self.shared.lock();
    loop {
      if cancelled() {
        return Err("cancelled".into());
      }
      let (data, _) = st.buf.since(0);
      if self.ends_with_marker(data) {
        st.read_pos = st.buf.end();
        return Ok(());
      }
      if st.ended {
        let shown = ansi::plain_text(data);
        drop(st);
        return Err(format!(
          "the shell exited before it showed its prompt{}: {}",
          self
            .transport
            .exit_code()
            .map(|c| format!(" (exit code {c})"))
            .unwrap_or_default(),
          tail_of(&shown)
        ));
      }
      if Instant::now() >= deadline {
        let shown = ansi::plain_text(data);
        drop(st);
        return Err(format!(
          "the shell did not show its prompt within {timeout:?}; it printed: {}",
          tail_of(&shown)
        ));
      }
      st = self.shared.wait(st, deadline);
    }
  }

  /// The dialect the session speaks.
  pub fn dialect(&self) -> Dialect {
    self.dialect
  }

  /// The transport, for hosts that need more of it.
  pub fn transport(&self) -> &Arc<dyn ShellTransport> {
    &self.transport
  }

  /// Whether the shell still runs and the session is open. Also false once
  /// the shell exited while a process it left keeps the terminal open.
  pub fn is_alive(&self) -> bool {
    if self.shared.closed.load(Ordering::Acquire) || self.shared.lock().ended {
      return false;
    }
    // Outside the state lock: the transport may take its own locks.
    self.transport.exit_code().is_none()
  }

  /// Ends the shell and the reader, and waits (boundedly) for both.
  /// Idempotent; never waits long.
  pub fn close(&self) {
    if self.shared.closed.swap(true, Ordering::AcqRel) {
      return;
    }
    let _cleanup = CleanupGuard::enter();
    self.shared.mark_ended();
    self.transport.close();
    let handle = self.reader.lock().unwrap_or_else(|e| e.into_inner()).take();
    join_reader(handle);
  }

  fn check_open(&self) -> Result<(), String> {
    if self.shared.closed.load(Ordering::Acquire) {
      return Err("the session is closed".into());
    }
    Ok(())
  }

  /// The shell has exited (or the channel dropped).
  fn exited_error(&self) -> String {
    if self.shared.closed.load(Ordering::Acquire) {
      return "the session is closed".into();
    }
    match self.transport.exit_code() {
      Some(code) => format!("the shell has exited (exit code {code})"),
      None => "the shell has exited".into(),
    }
  }

  /// Fails when the session is closed or the shell is gone.
  fn check_alive(&self) -> Result<(), String> {
    self.check_open()?;
    let mut watch = ExitWatch::new();
    watch.poll(self.transport.as_ref());
    if self.shared.lock().ended || watch.exited_at.is_some() {
      return Err(self.exited_error());
    }
    Ok(())
  }

  fn write_raw(&self, data: &[u8], cancelled: &dyn Fn() -> bool) -> Result<(), String> {
    self.check_open()?;
    self
      .transport
      .write_all(data, cancelled)
      .map_err(|e| match e {
        TransportError::Closed => self.exited_error(),
        TransportError::Cancelled => "cancelled".into(),
        TransportError::Other(message) => message,
      })
  }

  /// Writes `data`, giving up at `deadline` too: `Ok(false)` when the
  /// deadline passed first (a stopped shell whose input queue is full never
  /// takes it), so a wait never runs past its `timeout:`.
  fn write_until(
    &self,
    data: &[u8],
    deadline: Instant,
    cancelled: &dyn Fn() -> bool,
  ) -> Result<bool, String> {
    self.check_open()?;
    let stop = || cancelled() || Instant::now() >= deadline;
    match self.transport.write_all(data, &stop) {
      Ok(()) => Ok(true),
      Err(TransportError::Cancelled) if !cancelled() => Ok(false),
      Err(TransportError::Cancelled) => Err("cancelled".into()),
      Err(TransportError::Closed) => Err(self.exited_error()),
      Err(TransportError::Other(message)) => Err(message),
    }
  }

  /// A reply for a wait that timed out: the output from `out_from`, read.
  fn timeout_reply(&self, out_from: u64, echo: Option<&str>, raw: bool) -> Reply {
    let mut st = self.shared.lock();
    let (data, truncated) = st.buf.since(out_from);
    let output = self.render(data, truncated, echo, raw);
    st.read_pos = st.buf.end();
    Reply {
      state: ReplyState::Timeout,
      exit_code: -1,
      output,
    }
  }

  /// Types Ctrl-C, giving up after a short while (a stalled terminal).
  fn interrupt(&self) {
    let until = Instant::now() + INTERRUPT_WRITE;
    let _ = self
      .transport
      .write_all(CTRL_C, &|| Instant::now() >= until);
  }

  /// Whether `data` ends with the prompt marker (escapes and trailing
  /// whitespace aside).
  fn ends_with_marker(&self, data: &[u8]) -> bool {
    let marker = &self.marker[..];
    if data.len() < marker.len() {
      return false;
    }
    let trimmed = data.trim_ascii_end();
    if trimmed.ends_with(marker) {
      return true;
    }
    let tail = &data[data.len().saturating_sub(marker.len() + 256)..];
    ansi::strip_escapes(tail).trim_ascii_end().ends_with(marker)
  }

  /// The offset of the prompt marker at or after `*cursor` when it ends
  /// the output (escapes and trailing whitespace aside): the shell is at
  /// its prompt. A marker inside the output (`echo "$PS1"`) is not one. On
  /// a miss, moves `*cursor` on so the next call scans only new output.
  fn scan_marker(&self, st: &State, cursor: &mut u64) -> Option<u64> {
    let base = (*cursor).max(st.buf.start);
    let (data, _) = st.buf.since(*cursor);
    if let Some(i) = ansi::rfind(data, &self.marker)
      && is_blank(&data[i + self.marker.len()..])
    {
      return Some(base + i as u64);
    }
    let keep = self.marker.len() as u64 - 1;
    *cursor = st.buf.end().saturating_sub(keep).max(*cursor);
    None
  }

  /// The probe's answer in the output from `from`: where it starts, the
  /// status, and what the prompt prints before its marker (on the line
  /// after the answer). The last well-formed answer counts: under `set -x`
  /// the shell first traces the probe's command, whose `%d` is no status.
  fn probe_answer(&self, st: &State, from: u64) -> Option<(u64, i64, Vec<u8>)> {
    let base = from.max(st.buf.start);
    let (data, _) = st.buf.since(from);
    let mut found = None;
    let mut pos = 0;
    while let Some(i) = ansi::find(&data[pos..], &self.rc_prefix) {
      let at = pos + i;
      pos = at + self.rc_prefix.len();
      let rest = &data[pos..];
      let digits = rest
        .iter()
        .position(|&c| !(c.is_ascii_digit() || c == b'-'))
        .unwrap_or(rest.len());
      if !rest[digits..].starts_with(b"__") {
        continue;
      }
      let Some(code) = std::str::from_utf8(&rest[..digits])
        .ok()
        .and_then(|d| d.parse::<i32>().ok())
      else {
        continue;
      };
      found = Some((at, i64::from(code), pos + digits + 2));
    }
    let (at, code, after) = found?;
    let marker = after + ansi::find(&data[after..], &self.marker)?;
    let line = data[after..marker]
      .iter()
      .rposition(|&c| c == b'\n')
      .map_or(after, |nl| after + nl + 1);
    Some((base + at as u64, code, data[line..marker].to_vec()))
  }

  /// Takes the command lock, waiting while another operation holds it.
  fn acquire(
    &self,
    deadline: Option<Instant>,
    cancelled: &dyn Fn() -> bool,
  ) -> Result<Busy<'_>, String> {
    let mut st = self.shared.lock();
    loop {
      self.check_open()?;
      if cancelled() {
        return Err("cancelled".into());
      }
      if !st.busy {
        st.busy = true;
        return Ok(Busy(&self.shared));
      }
      let until = match deadline {
        Some(deadline) if Instant::now() >= deadline => {
          return Err("timed out waiting for another command on this session".into());
        }
        Some(deadline) => deadline,
        None => Instant::now() + SLICE,
      };
      st = self.shared.wait(st, until);
    }
  }

  /// Makes sure the shell is at its prompt: when the last command was not
  /// seen to complete and its prompt has not shown since, interrupts it
  /// (Ctrl-C) and waits for the prompt.
  fn ensure_prompt(&self, deadline: Instant, cancelled: &dyn Fn() -> bool) -> Result<(), String> {
    let from = {
      let mut st = self.shared.lock();
      let Some(pending) = st.pending_from else {
        return Ok(());
      };
      let mut cursor = pending;
      if self.scan_marker(&st, &mut cursor).is_some() {
        // It completed after it was left: the prompt is back.
        st.pending_from = None;
        return Ok(());
      }
      st.buf.end()
    };
    self.interrupt();
    let limit = deadline.min(Instant::now() + INTERRUPT_WAIT);
    let mut cursor = from;
    let mut watch = ExitWatch::new();
    loop {
      if cancelled() {
        return Err("cancelled".into());
      }
      self.check_open()?;
      watch.poll(self.transport.as_ref());
      let mut st = self.shared.lock();
      if watch.gone(&mut st) {
        drop(st);
        return Err(self.exited_error());
      }
      // Settled: the shell answered the interrupt and printed no more.
      if self.scan_marker(&st, &mut cursor).is_some()
        && watch.changed.elapsed() >= Duration::from_millis(20)
      {
        st.pending_from = None;
        st.read_pos = st.buf.end();
        return Ok(());
      }
      if Instant::now() >= limit {
        return Err(
          "the previous command still runs and did not stop on Ctrl-C: answer it with Shell.Send or Shell.Write, or close the session"
            .into(),
        );
      }
      drop(self.shared.wait(st, limit));
    }
  }

  /// Runs one command line at the prompt, interrupting a command that
  /// still runs. A line break (or NUL) in `command` is refused: the status
  /// is read after the first prompt, so later lines would race the probe.
  pub fn exec(
    &self,
    command: &str,
    timing: Timing,
    raw: bool,
    cancelled: &dyn Fn() -> bool,
  ) -> Result<Reply, String> {
    if command.contains(['\n', '\r', '\0']) {
      return Err(ONE_LINE.into());
    }
    let deadline = checked_deadline(timing.timeout, "timeout")?;
    let _busy = self.acquire(Some(deadline), cancelled)?;
    self.check_alive()?;
    self.ensure_prompt(deadline, cancelled)?;
    let from = {
      let mut st = self.shared.lock();
      let end = st.buf.end();
      st.pending_from = Some(end);
      st.busy_from = Some(end);
      end
    };
    let mut line = command.as_bytes().to_vec();
    line.extend_from_slice(self.dialect.enter());
    match self.write_until(&line, deadline, cancelled) {
      Ok(true) => {}
      // The shell takes no input (it is stopped, or a command left running
      // reads none): a partly typed line is cleared, as a user would.
      Ok(false) => {
        self.interrupt();
        return Ok(self.timeout_reply(from, Some(command), raw));
      }
      Err(e) => {
        self.interrupt();
        return Err(e);
      }
    }
    self.await_reply(
      from,
      from,
      Some(command),
      true,
      timing,
      deadline,
      raw,
      cancelled,
    )
  }

  /// Types `text` (and Enter, with `newline`) into whatever runs. When the
  /// command left running by an earlier `exec` or `send` has meanwhile
  /// completed (its prompt showed), nothing is typed (the text would run
  /// as a command at the prompt): the reply is that command's completion,
  /// with its exit code and the output not reported yet. So `send` with
  /// empty text and no newline resumes waiting for a quiet command.
  pub fn send(
    &self,
    text: &str,
    newline: bool,
    timing: Timing,
    raw: bool,
    cancelled: &dyn Fn() -> bool,
  ) -> Result<Reply, String> {
    let deadline = checked_deadline(timing.timeout, "timeout")?;
    let _busy = self.acquire(Some(deadline), cancelled)?;
    self.check_alive()?;
    let (watch_from, out_from, done) = {
      let mut st = self.shared.lock();
      let end = st.buf.end();
      let (watch_from, out_from, done) = match st.pending_from {
        Some(pending) => {
          let mut cursor = pending;
          let done = self.scan_marker(&st, &mut cursor).is_some();
          (pending, pending.max(st.read_pos), done)
        }
        None => {
          st.pending_from = Some(end);
          (end, end, false)
        }
      };
      st.busy_from = Some(out_from);
      (watch_from, out_from, done)
    };
    let echo = if done || !newline { None } else { Some(text) };
    if !done {
      let mut line = text.as_bytes().to_vec();
      if newline {
        line.extend_from_slice(self.dialect.enter());
      }
      if !line.is_empty() && !self.write_until(&line, deadline, cancelled)? {
        return Ok(self.timeout_reply(out_from, echo, raw));
      }
    }
    self.await_reply(
      watch_from, out_from, echo, false, timing, deadline, raw, cancelled,
    )
  }

  /// Waits for the command typed at `watch_from` to complete: its prompt
  /// marker, then the probe's answer. Reports the output from `out_from`.
  #[allow(clippy::too_many_arguments)]
  fn await_reply(
    &self,
    watch_from: u64,
    out_from: u64,
    echo: Option<&str>,
    interrupt_on_cancel: bool,
    timing: Timing,
    deadline: Instant,
    raw: bool,
    cancelled: &dyn Fn() -> bool,
  ) -> Result<Reply, String> {
    let mut cursor = watch_from;
    // Where the command's prompt shows, once seen, and where the probe's
    // answer is looked for.
    let mut prompt_at: Option<u64> = None;
    let mut probe_from: Option<u64> = None;
    // When the probe was typed: its answer may come a little past the
    // timeout (the command itself has completed).
    let mut probe_until = deadline;
    let mut watch = ExitWatch::new();
    loop {
      if cancelled() {
        // Stop what the command started, as a user would.
        if interrupt_on_cancel && probe_from.is_none() {
          self.interrupt();
        }
        return Err("cancelled".into());
      }
      self.check_open()?;
      watch.poll(self.transport.as_ref());
      let mut st = self.shared.lock();
      let end = st.buf.end();
      if watch.gone(&mut st) {
        // The command ended the shell (`exit 3`): its status is the shell's.
        let output = {
          let stop = prompt_at.unwrap_or(end).max(out_from);
          let (data, truncated) = st.buf.between(out_from, stop);
          self.render(data, truncated, echo, raw)
        };
        st.pending_from = None;
        st.read_pos = end;
        drop(st);
        let code = self.wait_exit_code();
        return Ok(Reply {
          state: ReplyState::Completed,
          exit_code: code.unwrap_or(-1),
          output,
        });
      }
      match probe_from {
        None => {
          if let Some(at) = self.scan_marker(&st, &mut cursor) {
            prompt_at = Some(at);
            probe_from = Some(end);
            probe_until = deadline.max(Instant::now() + PROBE_GRACE);
            drop(st);
            let mut probe = self.probe.clone();
            probe.extend_from_slice(self.dialect.enter());
            if !self.write_until(&probe, probe_until, cancelled)? {
              // A partly typed probe is cleared from the prompt.
              self.interrupt();
              return Ok(self.timeout_reply(out_from, echo, raw));
            }
            continue;
          }
        }
        Some(from) => {
          if let Some((answer_at, code, prefix)) = self.probe_answer(&st, from) {
            // The command's prompt is the last marker before the answer:
            // a marker the command printed itself (`echo "$PS1"`) may have
            // been taken for it while the command still ran.
            let at = {
              let lo = out_from.max(st.buf.start);
              let (span, _) = st.buf.between(lo, answer_at);
              ansi::rfind(span, &self.marker)
                .map(|i| lo + i as u64)
                .or(prompt_at)
                .unwrap_or(from)
                .max(out_from)
            };
            let (body, truncated) = st.buf.between(out_from, at);
            // What the prompt printed before its marker is not output.
            let body = match body.strip_suffix(prefix.as_slice()) {
              Some(cut) if !prefix.is_empty() => cut,
              _ => body,
            };
            let output = self.render(body, truncated, echo, raw);
            st.pending_from = None;
            st.read_pos = end;
            return Ok(Reply {
              state: ReplyState::Completed,
              exit_code: code,
              output,
            });
          }
        }
      }
      let now = Instant::now();
      let state = match probe_from {
        // The prompt was seen: the command completed; only the probe's
        // answer is awaited (a little past the timeout).
        Some(_) => (now >= probe_until).then_some(ReplyState::Timeout),
        None => {
          let quiet = watch.changed.elapsed();
          let asking = quiet >= QUESTION_QUIET.min(timing.quiet) && {
            let (data, _) = st.buf.since(out_from);
            awaits_answer(data)
          };
          if quiet >= timing.quiet || asking {
            Some(ReplyState::Interactive)
          } else if now >= deadline {
            Some(ReplyState::Timeout)
          } else {
            None
          }
        }
      };
      if let Some(state) = state {
        let (data, truncated) = st.buf.since(out_from);
        let output = self.render(data, truncated, echo, raw);
        st.read_pos = end;
        return Ok(Reply {
          state,
          exit_code: -1,
          output,
        });
      }
      drop(self.shared.wait(st, probe_until));
    }
  }

  /// The shell's exit status, waiting briefly for the transport to reap it.
  fn wait_exit_code(&self) -> Option<i64> {
    let deadline = Instant::now() + Duration::from_millis(500);
    loop {
      if let Some(code) = self.transport.exit_code() {
        return Some(code);
      }
      if Instant::now() >= deadline {
        return None;
      }
      std::thread::sleep(Duration::from_millis(5));
    }
  }

  /// Command output as text: markers and probe lines removed, escapes
  /// stripped unless `raw`, the echoed input line dropped (only where the
  /// terminal echoes), trailing line ends trimmed.
  fn render(&self, data: &[u8], truncated: bool, echo: Option<&str>, raw: bool) -> String {
    let bytes = ansi::remove_all(data, &self.marker);
    let bytes = ansi::remove_all(&bytes, &self.probe);
    let mut text = if raw {
      String::from_utf8_lossy(&bytes).into_owned()
    } else {
      ansi::plain_text(&bytes)
    };
    if !self.echo_off
      && let Some(echo) = echo.map(|e| e.lines().next().unwrap_or("").trim())
      && !echo.is_empty()
    {
      let first_end = text.find('\n');
      let first = &text[..first_end.unwrap_or(text.len())];
      if ansi::plain_text(first.as_bytes()).trim() == echo {
        text = match first_end {
          Some(i) => text[i + 1..].to_string(),
          None => String::new(),
        };
      }
    }
    let trimmed = text.trim_end_matches(['\n', '\r']);
    let mut out = String::with_capacity(trimmed.len() + TRUNCATED.len());
    if truncated {
      out.push_str(TRUNCATED);
    }
    out.push_str(trimmed);
    out
  }

  /// Waits up to `timeout` for `pattern` in the output not read yet. On a
  /// match, outputs the text through the match and reads past it; else
  /// outputs what is unread and leaves it unread.
  pub fn wait_for(
    &self,
    pattern: &regex::bytes::Regex,
    timeout: Duration,
    raw: bool,
    cancelled: &dyn Fn() -> bool,
  ) -> Result<WaitResult, String> {
    let deadline = checked_deadline(timeout, "timeout")?;
    let mut watch = ExitWatch::new();
    loop {
      if cancelled() {
        return Err("cancelled".into());
      }
      self.check_open()?;
      watch.poll(self.transport.as_ref());
      let mut st = self.shared.lock();
      let ended = watch.gone(&mut st);
      let base = st.read_pos.max(st.buf.start);
      let (data, truncated) = st.buf.between(st.read_pos, st.visible_end());
      let (text, map) = ansi::strip_mapped(data, &self.marker, raw);
      let prefix = if truncated { TRUNCATED } else { "" };
      if let Some(m) = pattern.find(&text) {
        let consumed = match m.end() {
          0 => 0,
          end => map[end - 1] + 1,
        };
        let output = format!("{prefix}{}", String::from_utf8_lossy(&text[..m.end()]));
        st.read_pos = base + consumed as u64;
        return Ok(WaitResult {
          matched: true,
          output,
        });
      }
      if ended || Instant::now() >= deadline {
        return Ok(WaitResult {
          matched: false,
          output: format!("{prefix}{}", String::from_utf8_lossy(&text)),
        });
      }
      drop(self.shared.wait(st, deadline));
    }
  }

  /// The output not read yet, marking it read. With a zero timeout, what
  /// is buffered now; else waits up to `timeout` for some output. While
  /// the shell runs, a character or (unless `raw`) an escape sequence cut
  /// at the end is held back for the next read.
  pub fn read(
    &self,
    timeout: Duration,
    raw: bool,
    cancelled: &dyn Fn() -> bool,
  ) -> Result<String, String> {
    let deadline = checked_deadline(timeout, "timeout")?;
    let mut watch = ExitWatch::new();
    loop {
      if cancelled() {
        return Err("cancelled".into());
      }
      self.check_open()?;
      watch.poll(self.transport.as_ref());
      let mut st = self.shared.lock();
      let ended = watch.gone(&mut st);
      let base = st.read_pos.max(st.buf.start);
      let (data, truncated) = st.buf.between(st.read_pos, st.visible_end());
      let take = if ended {
        data.len()
      } else {
        ansi::complete_len(data, !raw)
      };
      if take > 0 || ended || Instant::now() >= deadline {
        let bytes = ansi::remove_all(&data[..take], &self.marker);
        let text = if raw {
          String::from_utf8_lossy(&bytes).into_owned()
        } else {
          ansi::plain_text(&bytes)
        };
        st.read_pos = base + take as u64;
        return Ok(if truncated {
          format!("{TRUNCATED}{text}")
        } else {
          text
        });
      }
      drop(self.shared.wait(st, deadline));
    }
  }

  /// Writes `data` as it is, after any `exec` or `send` in progress (so it
  /// never lands between a command's prompt and its status probe). The
  /// shell is then not known to be at its prompt: the next `exec`
  /// interrupts first unless the prompt shows meanwhile.
  pub fn write(&self, data: &[u8], cancelled: &dyn Fn() -> bool) -> Result<(), String> {
    let _busy = self.acquire(None, cancelled)?;
    self.check_alive()?;
    {
      // Whatever was typed now runs from here: a command completed before
      // must not count as the one this input belongs to.
      let mut st = self.shared.lock();
      st.pending_from = Some(st.buf.end());
    }
    self.write_raw(data, cancelled)
  }

  /// Sets the terminal size.
  pub fn resize(&self, rows: u16, cols: u16) -> Result<(), String> {
    self.check_open()?;
    self.transport.resize(rows, cols)
  }
}

impl Drop for ShellSession {
  /// Never blocks the dropping thread (it may be the engine's): marks the
  /// session closed and wakes its waiters at once, then closes the
  /// transport and joins the reader on the shared runtime's blocking pool,
  /// tracked for `wait_for_cleanup`.
  fn drop(&mut self) {
    if self.shared.closed.swap(true, Ordering::AcqRel) {
      return;
    }
    self.shared.mark_ended();
    let transport = Arc::clone(&self.transport);
    let handle = self
      .reader
      .get_mut()
      .unwrap_or_else(|e| e.into_inner())
      .take();
    let cleanup = CleanupGuard::enter();
    drop(otter_io::runtime::runtime().spawn_blocking(move || {
      let _cleanup = cleanup;
      transport.close();
      join_reader(handle);
    }));
  }
}

/// Whether the output ends in a line that asks for an answer: an unfinished
/// last line ending like a question or a field (`Name? `, `Password:`,
/// `[y/N]`, `>`).
fn awaits_answer(data: &[u8]) -> bool {
  let tail = &data[data.len().saturating_sub(512)..];
  let text = ansi::plain_text(tail);
  let Some(last) = text.rsplit('\n').next() else {
    return false;
  };
  let line = last.trim_end().to_lowercase();
  if line.is_empty() {
    return false;
  }
  line.ends_with('?')
    || line.ends_with(':')
    || line.ends_with('>')
    || line.ends_with("[y/n]")
    || line.ends_with("(y/n)")
    || line.contains("password")
    || line.contains("passphrase")
    || line.contains("press enter")
    || line.contains("press any key")
}

/// Whether `data` holds only whitespace and escape sequences.
fn is_blank(data: &[u8]) -> bool {
  ansi::strip_escapes(data)
    .iter()
    .all(|c| matches!(c, b'\r' | b'\n' | b' ' | b'\t'))
}

/// The end of `text`, for messages.
fn tail_of(text: &str) -> String {
  let trimmed = text.trim();
  let chars: Vec<char> = trimmed.chars().collect();
  if chars.len() <= 400 {
    format!("{trimmed:?}")
  } else {
    format!(
      "...{:?}",
      chars[chars.len() - 400..].iter().collect::<String>()
    )
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn the_buffer_keeps_the_tail_at_a_boundary() {
    let mut b = Buffer {
      data: Vec::new(),
      start: 0,
      limit: 16,
    };
    b.push(b"line one\nline two\nline three\n");
    assert!(b.data.len() <= 16);
    assert_eq!(b.end(), 29);
    assert!(b.data.starts_with(b"line three") || b.data.starts_with(b"ine"));
    let (rest, truncated) = b.since(0);
    assert!(truncated);
    assert_eq!(rest, &b.data[..]);
    let (rest, truncated) = b.since(28);
    assert!(!truncated);
    assert_eq!(rest, b"\n");
    assert_eq!(b.since(40).0, b"");
    assert_eq!(b.between(28, 29), (&b"\n"[..], false));
    assert_eq!(b.between(29, 28), (&b""[..], false));
    assert!(b.between(0, 0).1);

    // Tiny limits and multi-byte characters never panic or split one.
    for limit in 1..8 {
      let mut b = Buffer {
        data: Vec::new(),
        start: 0,
        limit,
      };
      for _ in 0..50 {
        b.push("héllo wörld ✓".as_bytes());
        assert!(std::str::from_utf8(&b.data).is_ok() || b.data.is_empty());
      }
      assert_eq!(b.end(), 50 * "héllo wörld ✓".len() as u64);
    }
  }

  #[test]
  fn dialects_by_name() {
    assert_eq!(Dialect::of_shell("/usr/bin/bash"), Dialect::Bash);
    assert_eq!(Dialect::of_shell("zsh"), Dialect::Zsh);
    assert_eq!(Dialect::of_shell("/bin/sh"), Dialect::Posix);
    assert_eq!(Dialect::of_shell("dash"), Dialect::Posix);
    assert_eq!(
      Dialect::of_shell(r"C:\Windows\System32\cmd.exe"),
      Dialect::Cmd
    );
    assert_eq!(Dialect::of_shell("pwsh.exe"), Dialect::PowerShell);
    // The marker never appears whole in the line that sets it.
    for d in [
      Dialect::Bash,
      Dialect::Zsh,
      Dialect::Posix,
      Dialect::Cmd,
      Dialect::PowerShell,
    ] {
      assert!(!d.init("abc").contains("__OTTER_P_abc__"), "{d:?}");
      assert!(!d.probe("abc").contains("__OTTER_RC_abc_"), "{d:?}");
    }
    // POSIX shells: echo and canonical input off, signals kept.
    let init = Dialect::Bash.init("abc");
    assert!(init.contains("stty -echo -icanon"), "{init}");
    assert!(!init.contains("isig"), "{init}");
    // PowerShell reads `$?` before anything else, then `$LASTEXITCODE`.
    let probe = Dialect::PowerShell.probe("abc");
    assert!(probe.starts_with("$__otr_ok = $?;"), "{probe}");
    assert!(probe.contains("elseif ($__otr_rc)"), "{probe}");
    assert!(probe.contains("$global:LASTEXITCODE = 0;"), "{probe}");
  }

  #[test]
  fn answers_are_recognized() {
    assert!(awaits_answer(b"Name? "));
    assert!(awaits_answer(b"\x1b[1mPassword:\x1b[0m "));
    assert!(awaits_answer(b"Continue [Y/n]"));
    assert!(!awaits_answer(b"done\n"));
    assert!(!awaits_answer(b""));
    assert!(!awaits_answer(b"working"));
  }
}
