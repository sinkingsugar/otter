//! [`PtyTransport`]: a local shell on a pseudo-terminal (`portable-pty`).
//!
//! **Setup.** Everything that can fail is prepared before the shell is
//! spawned: the terminal pair, the working directory (always explicit: with
//! none, `portable-pty` would start the shell in `$HOME`), and on Unix two
//! close-on-exec duplicates of the master's descriptor
//! (`fcntl(F_DUPFD_CLOEXEC)`, atomic, so a process spawned concurrently by
//! another thread never inherits them), one to read and one to write. Once
//! the shell runs, nothing can fail, so a started shell is never leaked.
//! The slave side is dropped right after the spawn, so the master reads end
//! of file (EIO) once the shell and everything it started have closed the
//! terminal.
//!
//! **I/O (Unix).** The master's open file description is non-blocking
//! (`O_NONBLOCK` is shared by every duplicate). The reader waits with
//! `poll(POLLIN)` and the writer with `poll(POLLOUT)`, both in short slices,
//! writing partial chunks; each slice checks whether the transport was
//! closed (and the writer, the caller's cancellation). A shell that reads
//! no input can therefore never pin a writer, and [`ShellTransport::close`]
//! never waits for one. The descriptors live in `Arc`s: an in-flight read
//! or write holds its own reference for the length of one slice, and
//! `close` drops the transport's, so nothing leaks and no descriptor number
//! is reused under a running `poll`.
//!
//! **The child.** The child handle, its exit status and whether it was
//! reaped live behind one mutex: it is polled (`try_wait`) and signalled
//! under the same lock, so the process group is never signalled after the
//! shell was reaped (when its id could name another group). A transient
//! `try_wait` error is not taken as reaped.
//!
//! **Closing** (idempotent): the descriptors are dropped, the shell's
//! process group gets SIGHUP (an interactive bash passes it on to its jobs)
//! and, if the shell has not exited after a short grace, SIGKILL; the child
//! is killed and reaped with a bounded wait. The process group is the
//! shell's pid (`portable-pty` starts the shell as a session leader); a pid
//! that could address more than one process group by mistake (0, 1, or out
//! of range) is never signalled as a group.
//!
//! On Windows (ConPTY) reads and writes block in the OS; `close` does not
//! wait for them (it only takes the handles it can get), and a write is
//! interrupted only between calls.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};

use super::transport::{ReadOutcome, ShellTransport, TransportError};
use crate::sandbox::SandboxPolicy;

#[cfg(not(unix))]
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

/// How long one `poll` in `read_into` or `write_all` waits (Unix).
#[cfg(unix)]
const IO_SLICE_MS: i32 = 25;
/// How long the shell gets to exit on SIGHUP before SIGKILL.
#[cfg(unix)]
const HANGUP_GRACE: Duration = Duration::from_millis(150);
/// How long closing waits to reap the killed shell.
const REAP_WAIT: Duration = Duration::from_millis(500);

/// What to start: the shell, its arguments, directory, environment, and
/// optional OS sandbox policy.
#[derive(Clone, Debug, Default)]
pub struct PtyCommand {
  pub program: String,
  pub args: Vec<String>,
  /// The working directory; the process's current directory when `None`
  /// (never `$HOME`).
  pub cwd: Option<PathBuf>,
  /// Set on top of the inherited environment.
  pub env: Vec<(String, String)>,
  pub rows: u16,
  pub cols: u16,
  /// Optional OS sandbox policy enforced on the spawned shell.
  pub sandbox: Option<SandboxPolicy>,
}

enum MasterHandle {
  Portable(Box<dyn MasterPty + Send>),
  #[cfg(target_os = "linux")]
  Fd(OwnedFd),
}

impl MasterHandle {
  fn resize(&self, rows: u16, cols: u16) -> Result<(), String> {
    match self {
      MasterHandle::Portable(master) => master
        .resize(PtySize {
          rows,
          cols,
          pixel_width: 0,
          pixel_height: 0,
        })
        .map_err(|e| format!("cannot resize the terminal: {e}")),
      #[cfg(target_os = "linux")]
      MasterHandle::Fd(fd) => set_winsize(fd.as_raw_fd(), rows, cols),
    }
  }
}

enum ChildHandle {
  Portable(Box<dyn Child + Send + Sync>),
  #[cfg(target_os = "linux")]
  Std(std::process::Child),
}

impl ChildHandle {
  fn try_wait(&mut self) -> std::io::Result<Option<i64>> {
    match self {
      ChildHandle::Portable(child) => child
        .try_wait()
        .map(|opt| opt.map(|status| i64::from(status.exit_code()))),
      #[cfg(target_os = "linux")]
      ChildHandle::Std(child) => {
        use std::os::unix::process::ExitStatusExt;
        child.try_wait().map(|opt| {
          opt.map(|status| {
            status
              .code()
              .map(i64::from)
              .or_else(|| status.signal().map(|s| 128 + i64::from(s)))
              .unwrap_or(1)
          })
        })
      }
    }
  }

  fn kill(&mut self) -> std::io::Result<()> {
    match self {
      ChildHandle::Portable(child) => child.kill(),
      #[cfg(target_os = "linux")]
      ChildHandle::Std(child) => child.kill(),
    }
  }
}

/// The child, its exit status, and whether it was reaped: one lock, so
/// polling and signalling never race.
struct ChildState {
  child: ChildHandle,
  exit_code: Option<i64>,
  reaped: bool,
}

impl ChildState {
  /// Polls the child once (unless it was reaped); whether it is reaped now.
  fn poll(&mut self) -> bool {
    if self.reaped {
      return true;
    }
    match self.child.try_wait() {
      Ok(Some(code)) => {
        self.exit_code = Some(code);
        self.reaped = true;
      }
      Ok(None) => {}
      // Not ours to wait for any more (reaped elsewhere): nothing left to
      // wait on or to signal. Any other error is transient.
      Err(e) => self.reaped = no_such_child(&e),
    }
    self.reaped
  }
}

/// Reaps the child on a detached thread once closing gave up waiting for
/// it (a slow kill), so it never stays a zombie. Polls with a growing pause
/// (at most 100 ms) rather than a blocking `wait`, so `exit_code` callers
/// never wait on the lock.
fn reap_detached(child: Arc<Mutex<ChildState>>) {
  let _ = std::thread::Builder::new()
    .name("otter-pty-reap".into())
    .spawn(move || {
      let mut pause = Duration::from_millis(5);
      loop {
        if child.lock().unwrap_or_else(|e| e.into_inner()).poll() {
          return;
        }
        std::thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_millis(100));
      }
    });
}

#[cfg(unix)]
fn no_such_child(e: &std::io::Error) -> bool {
  e.raw_os_error() == Some(libc::ECHILD)
}

#[cfg(not(unix))]
fn no_such_child(_: &std::io::Error) -> bool {
  false
}

/// A shell on a local pseudo-terminal.
pub struct PtyTransport {
  closed: AtomicBool,
  master: Mutex<Option<MasterHandle>>,
  #[cfg(unix)]
  reader: Mutex<Option<Arc<OwnedFd>>>,
  #[cfg(unix)]
  writer: Mutex<Option<Arc<OwnedFd>>>,
  #[cfg(not(unix))]
  reader: Mutex<Option<Box<dyn Read + Send>>>,
  #[cfg(not(unix))]
  writer: Mutex<Option<Box<dyn Write + Send>>>,
  /// Shared with a detached reaper when closing could not reap in time.
  child: Arc<Mutex<ChildState>>,
  pid: Option<u32>,
}

/// A close-on-exec duplicate of `fd`, made atomically.
#[cfg(unix)]
fn dup_cloexec(fd: RawFd) -> Result<OwnedFd, String> {
  // SAFETY: `fcntl(F_DUPFD_CLOEXEC)` takes plain integers and returns a new
  // descriptor we own, or -1 (checked).
  let dup = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
  if dup < 0 {
    return Err(format!(
      "cannot duplicate the pseudo-terminal: {}",
      std::io::Error::last_os_error()
    ));
  }
  // SAFETY: `dup` is a fresh descriptor nothing else owns.
  Ok(unsafe { OwnedFd::from_raw_fd(dup) })
}

/// Sets `O_NONBLOCK` on `fd`'s open file description.
#[cfg(unix)]
fn set_nonblocking(fd: RawFd) -> Result<(), String> {
  // SAFETY: `fcntl` on a descriptor we hold open, with integer arguments.
  let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
  // SAFETY: as above.
  if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
    return Err(format!(
      "cannot make the pseudo-terminal non-blocking: {}",
      std::io::Error::last_os_error()
    ));
  }
  Ok(())
}

/// Waits up to one slice for `events` on `fd`: the returned events, or
/// `None` on a timeout or an interrupted wait.
#[cfg(unix)]
fn poll_one(fd: RawFd, events: libc::c_short) -> Result<Option<libc::c_short>, std::io::Error> {
  let mut pfd = libc::pollfd {
    fd,
    events,
    revents: 0,
  };
  // SAFETY: one valid pollfd, owned for the call.
  let ready = unsafe { libc::poll(&mut pfd, 1, IO_SLICE_MS) };
  if ready < 0 {
    let err = std::io::Error::last_os_error();
    return if err.kind() == std::io::ErrorKind::Interrupted {
      Ok(None)
    } else {
      Err(err)
    };
  }
  Ok((ready > 0).then_some(pfd.revents))
}

#[cfg(target_os = "linux")]
fn set_winsize(fd: RawFd, rows: u16, cols: u16) -> Result<(), String> {
  let ws = libc::winsize {
    ws_row: rows,
    ws_col: cols,
    ws_xpixel: 0,
    ws_ypixel: 0,
  };
  // SAFETY: `TIOCSWINSZ` on a valid open PTY fd with a valid `winsize` struct.
  if unsafe { libc::ioctl(fd, libc::TIOCSWINSZ as _, &ws) } < 0 {
    return Err(format!(
      "cannot resize the terminal: {}",
      std::io::Error::last_os_error()
    ));
  }
  Ok(())
}

/// Starts a Landlock-sandboxed shell on a Linux PTY without `portable-pty`, so
/// `setsid`, `TIOCSCTTY`, and `landlock_restrict_self` run in an
/// async-signal-safe `pre_exec` right before `execve`.
#[cfg(target_os = "linux")]
fn spawn_sandboxed_linux(
  command: &PtyCommand,
  cwd: &std::path::Path,
  policy: &SandboxPolicy,
) -> Result<PtyTransport, String> {
  use std::os::unix::process::CommandExt;
  use std::process::{Command, Stdio};

  match std::fs::metadata(cwd) {
    Ok(meta) if meta.is_dir() => {}
    Ok(_) => return Err(format!("cwd {} is not a directory", cwd.display())),
    Err(e) => return Err(format!("cwd {}: {e}", cwd.display())),
  }

  // Build and populate the Landlock ruleset FD in the parent before fork.
  let ruleset = crate::sandbox::linux::build_landlock_ruleset(policy)?;

  // Open a fresh PTY master/slave pair with O_CLOEXEC.
  // SAFETY: `posix_openpt` takes integer flags and returns a new fd or -1.
  let master_raw = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC) };
  if master_raw < 0 {
    return Err(format!(
      "cannot open a pseudo-terminal: {}",
      std::io::Error::last_os_error()
    ));
  }
  // SAFETY: `master_raw` is a newly opened descriptor owned by us.
  let master = unsafe { OwnedFd::from_raw_fd(master_raw) };

  // SAFETY: `grantpt` and `unlockpt` operate on our open PTY master fd.
  if unsafe { libc::grantpt(master.as_raw_fd()) } < 0 {
    return Err(format!(
      "grantpt failed: {}",
      std::io::Error::last_os_error()
    ));
  }
  if unsafe { libc::unlockpt(master.as_raw_fd()) } < 0 {
    return Err(format!(
      "unlockpt failed: {}",
      std::io::Error::last_os_error()
    ));
  }
  set_winsize(master.as_raw_fd(), command.rows, command.cols)?;

  // Read the slave PTY path and open it with O_CLOEXEC.
  let mut name_buf = [0 as libc::c_char; 256];
  // SAFETY: `ptsname_r` writes a NUL-terminated path into `name_buf`.
  let rc = unsafe { libc::ptsname_r(master.as_raw_fd(), name_buf.as_mut_ptr(), name_buf.len()) };
  if rc != 0 {
    return Err(format!(
      "ptsname_r failed: {}",
      std::io::Error::from_raw_os_error(rc)
    ));
  }
  // SAFETY: `name_buf` is NUL-terminated from `ptsname_r`.
  let slave_raw = unsafe {
    libc::open(
      name_buf.as_ptr(),
      libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
    )
  };
  if slave_raw < 0 {
    return Err(format!(
      "cannot open slave pseudo-terminal: {}",
      std::io::Error::last_os_error()
    ));
  }
  // SAFETY: `slave_raw` is a newly opened descriptor owned by us.
  let slave = unsafe { OwnedFd::from_raw_fd(slave_raw) };

  // Prepare non-blocking close-on-exec master duplicates for reader and writer.
  let reader = dup_cloexec(master.as_raw_fd())?;
  let writer = dup_cloexec(master.as_raw_fd())?;
  set_nonblocking(writer.as_raw_fd())?;

  let stdin_fd = dup_cloexec(slave.as_raw_fd())?;
  let stdout_fd = dup_cloexec(slave.as_raw_fd())?;
  let stderr_fd = slave;

  let mut cmd = Command::new(&command.program);
  cmd.args(&command.args);
  cmd.current_dir(cwd);
  for (key, value) in &command.env {
    cmd.env(key, value);
  }
  cmd.stdin(Stdio::from(stdin_fd));
  cmd.stdout(Stdio::from(stdout_fd));
  cmd.stderr(Stdio::from(stderr_fd));

  let ruleset_fd = ruleset.as_raw_fd();
  // SAFETY: only async-signal-safe syscalls run in `pre_exec` (`setsid`,
  // `ioctl(TIOCSCTTY)`, `prctl(PR_SET_NO_NEW_PRIVS)`, `landlock_restrict_self`).
  // `ruleset` stays open across `cmd.spawn()` and has `FD_CLOEXEC`.
  unsafe {
    cmd.pre_exec(move || {
      if libc::setsid() < 0 {
        return Err(std::io::Error::last_os_error());
      }
      if libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
        return Err(std::io::Error::last_os_error());
      }
      crate::sandbox::linux::apply_landlock_pre_exec(ruleset_fd)
    });
  }

  let child = cmd
    .spawn()
    .map_err(|e| format!("cannot start {}: {e}", command.program))?;
  drop(ruleset);

  let pid = Some(child.id());
  Ok(PtyTransport {
    closed: AtomicBool::new(false),
    master: Mutex::new(Some(MasterHandle::Fd(master))),
    reader: Mutex::new(Some(Arc::new(reader))),
    writer: Mutex::new(Some(Arc::new(writer))),
    child: Arc::new(Mutex::new(ChildState {
      child: ChildHandle::Std(child),
      exit_code: None,
      reaped: false,
    })),
    pid,
  })
}

impl PtyTransport {
  /// Starts `command` on a new pseudo-terminal.
  pub fn spawn(command: &PtyCommand) -> Result<PtyTransport, String> {
    let cwd = match &command.cwd {
      Some(dir) => dir.clone(),
      None => std::env::current_dir().map_err(|e| format!("no working directory: {e}"))?,
    };

    #[cfg(target_os = "linux")]
    if let Some(ref policy) = command.sandbox {
      return spawn_sandboxed_linux(command, &cwd, policy);
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    if command.sandbox.is_some() {
      return Err("OS process sandboxing is not supported on this platform".into());
    }

    #[cfg(target_os = "macos")]
    let (program, args) = match &command.sandbox {
      Some(policy) => crate::sandbox::wrap_seatbelt(policy, &command.program, &command.args)?,
      None => (command.program.clone(), command.args.clone()),
    };
    #[cfg(not(target_os = "macos"))]
    let (program, args) = (command.program.clone(), command.args.clone());

    let system = native_pty_system();
    let pair = system
      .openpty(PtySize {
        rows: command.rows,
        cols: command.cols,
        pixel_width: 0,
        pixel_height: 0,
      })
      .map_err(|e| format!("cannot open a pseudo-terminal: {e}"))?;
    #[cfg(unix)]
    let (reader, writer) = {
      let fd = pair
        .master
        .as_raw_fd()
        .ok_or_else(|| "the pseudo-terminal has no descriptor".to_string())?;
      let reader = dup_cloexec(fd)?;
      let writer = dup_cloexec(fd)?;
      // Shared by the master and both duplicates: reads and writes wait in
      // `poll` slices instead of blocking.
      set_nonblocking(writer.as_raw_fd())?;
      (Arc::new(reader), Arc::new(writer))
    };
    #[cfg(not(unix))]
    let (reader, writer) = (
      pair
        .master
        .try_clone_reader()
        .map_err(|e| format!("cannot read the pseudo-terminal: {e}"))?,
      pair
        .master
        .take_writer()
        .map_err(|e| format!("cannot write to the pseudo-terminal: {e}"))?,
    );
    let mut argv: Vec<OsString> = vec![OsString::from(&program)];
    argv.extend(args.iter().map(OsString::from));
    let mut builder = CommandBuilder::from_argv(argv);
    // Checked last, right before the spawn.
    match std::fs::metadata(&cwd) {
      Ok(meta) if meta.is_dir() => {}
      Ok(_) => return Err(format!("cwd {} is not a directory", cwd.display())),
      Err(e) => return Err(format!("cwd {}: {e}", cwd.display())),
    }
    builder.cwd(&cwd);
    for (key, value) in &command.env {
      builder.env(key, value);
    }
    let child = pair
      .slave
      .spawn_command(builder)
      .map_err(|e| format!("cannot start {}: {e}", command.program))?;
    // From here nothing can fail. The shell holds its own descriptors to
    // the terminal: dropping ours lets the master see end of file once the
    // shell's side is closed.
    drop(pair.slave);
    let pid = child.process_id();
    Ok(PtyTransport {
      closed: AtomicBool::new(false),
      master: Mutex::new(Some(MasterHandle::Portable(pair.master))),
      reader: Mutex::new(Some(reader)),
      writer: Mutex::new(Some(writer)),
      child: Arc::new(Mutex::new(ChildState {
        child: ChildHandle::Portable(child),
        exit_code: None,
        reaped: false,
      })),
      pid,
    })
  }

  /// The shell's process id, when the platform gives one.
  pub fn process_id(&self) -> Option<u32> {
    self.pid
  }

  fn child(&self) -> std::sync::MutexGuard<'_, ChildState> {
    self.child.lock().unwrap_or_else(|e| e.into_inner())
  }

  /// Waits up to `limit` for the shell to be reaped.
  fn reap_within(&self, limit: Duration) -> bool {
    let deadline = Instant::now().checked_add(limit);
    loop {
      if self.child().poll() {
        return true;
      }
      if deadline.is_none_or(|d| Instant::now() >= d) {
        return false;
      }
      std::thread::sleep(Duration::from_millis(5));
    }
  }

  /// Signals the shell's process group (Unix) unless the shell was reaped,
  /// checked under the same lock as the signal: an unreaped shell (running
  /// or a zombie) keeps its pid, so `-pid` names its group and no other.
  /// Never signals 0 or 1 as a group, which would address the caller's
  /// group or every process.
  #[cfg(unix)]
  fn signal_group(&self, signal: libc::c_int) {
    let Some(pid) = self.pid.and_then(|p| libc::pid_t::try_from(p).ok()) else {
      return;
    };
    if pid <= 1 {
      return;
    }
    let state = self.child();
    if state.reaped {
      return;
    }
    // SAFETY: `kill` takes plain integers; `-pid` names exactly the group
    // whose leader is the shell (a session leader `portable-pty` started),
    // which cannot be reaped while we hold `state`.
    unsafe {
      libc::kill(-pid, signal);
    }
  }

  /// Kills the shell itself unless it was reaped (under the same lock).
  fn kill_child(&self) {
    let mut state = self.child();
    if !state.reaped {
      let _ = state.child.kill();
    }
  }

  /// The descriptor an in-flight operation holds for one slice.
  #[cfg(unix)]
  fn descriptor(&self, slot: &Mutex<Option<Arc<OwnedFd>>>) -> Option<Arc<OwnedFd>> {
    let guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    if self.closed.load(Ordering::Acquire) {
      return None;
    }
    guard.as_ref().map(Arc::clone)
  }

  /// The raw descriptors (reader, writer), for tests of their flags.
  #[cfg(all(unix, test))]
  fn raw_descriptors(&self) -> (RawFd, RawFd) {
    let fd = |slot: &Mutex<Option<Arc<OwnedFd>>>| {
      slot
        .lock()
        .unwrap()
        .as_ref()
        .map(|fd| fd.as_raw_fd())
        .unwrap()
    };
    (fd(&self.reader), fd(&self.writer))
  }
}

impl ShellTransport for PtyTransport {
  #[cfg(unix)]
  fn read_into(&self, buf: &mut [u8]) -> ReadOutcome {
    let Some(fd) = self.descriptor(&self.reader) else {
      return ReadOutcome::Ended;
    };
    match poll_one(fd.as_raw_fd(), libc::POLLIN) {
      Ok(None) => return ReadOutcome::Retry,
      Ok(Some(_)) => {}
      Err(_) => return ReadOutcome::Ended,
    }
    // SAFETY: `buf` is valid for `buf.len()` bytes; `fd` is open (we hold
    // a reference to it).
    let n = unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
    match n {
      0 => ReadOutcome::Ended,
      n if n > 0 => ReadOutcome::Data(n as usize),
      _ => match std::io::Error::last_os_error().kind() {
        std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock => ReadOutcome::Retry,
        // EIO: the shell's side of the terminal is closed.
        _ => ReadOutcome::Ended,
      },
    }
  }

  #[cfg(not(unix))]
  fn read_into(&self, buf: &mut [u8]) -> ReadOutcome {
    if self.closed.load(Ordering::Acquire) {
      return ReadOutcome::Ended;
    }
    let mut guard = self.reader.lock().unwrap_or_else(|e| e.into_inner());
    let Some(reader) = guard.as_mut() else {
      return ReadOutcome::Ended;
    };
    match reader.read(buf) {
      Ok(0) => ReadOutcome::Ended,
      Ok(n) => ReadOutcome::Data(n),
      Err(e) if e.kind() == std::io::ErrorKind::Interrupted => ReadOutcome::Retry,
      Err(_) => ReadOutcome::Ended,
    }
  }

  #[cfg(unix)]
  fn write_all(&self, data: &[u8], cancelled: &dyn Fn() -> bool) -> Result<(), TransportError> {
    let Some(fd) = self.descriptor(&self.writer) else {
      return Err(TransportError::Closed);
    };
    let mut rest = data;
    while !rest.is_empty() {
      if self.closed.load(Ordering::Acquire) {
        return Err(TransportError::Closed);
      }
      if cancelled() {
        return Err(TransportError::Cancelled);
      }
      let revents = match poll_one(fd.as_raw_fd(), libc::POLLOUT) {
        Ok(None) => continue,
        Ok(Some(revents)) => revents,
        Err(e) => {
          return Err(TransportError::Other(format!(
            "cannot write to the shell: {e}"
          )));
        }
      };
      if revents & libc::POLLOUT == 0 && revents & (libc::POLLHUP | libc::POLLERR) != 0 {
        return Err(TransportError::Closed);
      }
      // SAFETY: `rest` is valid for `rest.len()` bytes; `fd` is open.
      let n = unsafe { libc::write(fd.as_raw_fd(), rest.as_ptr().cast(), rest.len()) };
      if n > 0 {
        rest = &rest[(n as usize).min(rest.len())..];
        continue;
      }
      let err = std::io::Error::last_os_error();
      match err.raw_os_error() {
        Some(libc::EIO) | Some(libc::EPIPE) => return Err(TransportError::Closed),
        _ if matches!(
          err.kind(),
          std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
        ) => {}
        _ if n == 0 => {}
        _ => {
          return Err(TransportError::Other(format!(
            "cannot write to the shell: {err}"
          )));
        }
      }
    }
    Ok(())
  }

  #[cfg(not(unix))]
  fn write_all(&self, data: &[u8], cancelled: &dyn Fn() -> bool) -> Result<(), TransportError> {
    if self.closed.load(Ordering::Acquire) {
      return Err(TransportError::Closed);
    }
    if cancelled() {
      return Err(TransportError::Cancelled);
    }
    let mut guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
    let Some(writer) = guard.as_mut() else {
      return Err(TransportError::Closed);
    };
    writer
      .write_all(data)
      .and_then(|()| writer.flush())
      .map_err(|e| TransportError::Other(format!("cannot write to the shell: {e}")))
  }

  fn resize(&self, rows: u16, cols: u16) -> Result<(), String> {
    let guard = self.master.lock().unwrap_or_else(|e| e.into_inner());
    let Some(master) = guard.as_ref() else {
      return Err("the session is closed".into());
    };
    master.resize(rows, cols)
  }

  fn close(&self) {
    if self.closed.swap(true, Ordering::AcqRel) {
      return;
    }
    #[cfg(unix)]
    {
      // In-flight reads and writes keep their own reference for at most
      // one slice and see `closed`.
      self.writer.lock().unwrap_or_else(|e| e.into_inner()).take();
      self.reader.lock().unwrap_or_else(|e| e.into_inner()).take();
      self.signal_group(libc::SIGHUP);
      if !self.reap_within(HANGUP_GRACE) {
        self.signal_group(libc::SIGKILL);
      }
    }
    if !self.child().poll() {
      self.kill_child();
      if !self.reap_within(REAP_WAIT) {
        reap_detached(Arc::clone(&self.child));
      }
    }
    // A blocked ConPTY read or write holds its handle; it is dropped with
    // the transport.
    #[cfg(not(unix))]
    {
      if let Ok(mut writer) = self.writer.try_lock() {
        writer.take();
      }
      if let Ok(mut reader) = self.reader.try_lock() {
        reader.take();
      }
    }
    self.master.lock().unwrap_or_else(|e| e.into_inner()).take();
  }

  fn poll_interval_ms(&self) -> u64 {
    // `read_into` waits in `poll` itself on Unix.
    if cfg!(unix) { 0 } else { 50 }
  }

  fn exit_code(&self) -> Option<i64> {
    let mut state = self.child();
    state.poll();
    state.exit_code
  }
}

impl Drop for PtyTransport {
  fn drop(&mut self) {
    self.close();
  }
}

#[cfg(all(test, unix))]
mod tests {
  use super::*;

  fn sh() -> PtyTransport {
    PtyTransport::spawn(&PtyCommand {
      program: "/bin/sh".into(),
      args: Vec::new(),
      cwd: None,
      env: Vec::new(),
      rows: 24,
      cols: 80,
      sandbox: None,
    })
    .unwrap()
  }

  #[test]
  fn duplicated_descriptors_are_close_on_exec_and_non_blocking() {
    let transport = sh();
    let (reader, writer) = transport.raw_descriptors();
    for fd in [reader, writer] {
      // SAFETY: querying flags of descriptors the transport holds open.
      let fd_flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
      assert!(fd_flags >= 0);
      assert_ne!(fd_flags & libc::FD_CLOEXEC, 0, "fd {fd} is inherited");
      // SAFETY: as above.
      let fl = unsafe { libc::fcntl(fd, libc::F_GETFL) };
      assert_ne!(fl & libc::O_NONBLOCK, 0, "fd {fd} blocks");
    }
    // An unrelated child does not inherit them.
    let out = std::process::Command::new("/bin/sh")
      .arg("-c")
      .arg(format!(
        "for fd in {reader} {writer}; do [ -e /dev/fd/$fd ] && echo open $fd; done; true"
      ))
      .output()
      .unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "");
    transport.close();
    // Closing waits for the killed shell for a while only, and leaves a slow
    // one to a thread of its own (a busy macOS runner takes longer).
    assert!(transport.reap_within(Duration::from_secs(20)), "a zombie");
  }

  #[test]
  fn a_stalled_write_returns_on_cancel_and_on_close() {
    // `sh` reading nothing: stop it so the terminal's input queue fills.
    let transport = Arc::new(sh());
    let pid = transport.process_id().unwrap() as libc::pid_t;
    // SAFETY: stopping the shell we started.
    unsafe {
      libc::kill(pid, libc::SIGSTOP);
    }
    // Whole lines, so the line discipline queues them rather than
    // discarding an overlong line.
    let big = [[b'x'; 63].as_slice(), b"\n"].concat().repeat(1 << 14);
    let started = Instant::now();
    let until = started + Duration::from_millis(200);
    let result = transport.write_all(&big, &|| Instant::now() >= until);
    assert_eq!(result, Err(TransportError::Cancelled));
    assert!(started.elapsed() < Duration::from_secs(2));

    let writer = {
      let transport = Arc::clone(&transport);
      std::thread::spawn(move || transport.write_all(&big, &|| false))
    };
    std::thread::sleep(Duration::from_millis(100));
    let started = Instant::now();
    transport.close();
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(writer.join().unwrap(), Err(TransportError::Closed));
    assert!(started.elapsed() < Duration::from_secs(2));
  }
}
