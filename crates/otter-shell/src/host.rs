//! Host execution hook ([`ProcessHost`], [`ProcessHostService`]): lets an
//! external host intercept `Process.Run`, `Process.Shell`, and `Shell.Open`
//! after argument, `FsAccess` working-directory, and `ProcessSandbox`
//! intersection resolution.
//!
//! Register a host implementation in `mesh.services_mut()` via
//! [`ProcessHostService::new`]. When no [`ProcessHostService`] is registered,
//! shards skip this hook with zero overhead and execute locally.
//!
//! The hook supports:
//! - Allowing local execution as-is (with built-in OS sandboxing when active).
//! - Rewriting the local command `(program, args, env, cwd)` — for example to
//!   wrap execution in a host-managed sandbox or `posix_spawn` helper, with an
//!   explicit flag controlling whether built-in OS sandboxing still applies.
//! - Suspending on async host approval or refusing with a reason (cooperating
//!   with wire cancellation).
//! - Executing the process directly in the host and returning [`ProcessOutput`]
//!   (e.g. a remote host or guest VM on mobile platforms without local process
//!   spawning).
//! - Returning a custom `Arc<dyn ShellTransport>` for `Shell.Open`.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use otter_core::service::Services;
use otter_io::runtime::CancellationToken;

use crate::sandbox::SandboxPolicy;
#[cfg(feature = "pty")]
use crate::session::{Dialect, ShellTransport};

/// Boxed future returned by [`ProcessHost`] methods.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Resolved one-shot process invocation passed to
/// [`ProcessHost::prepare_process`], after argument validation, `FsAccess`
/// working-directory resolution, and `ProcessSandbox` intersection.
#[derive(Clone, Debug)]
pub struct ProcessRequest {
  /// The shard name (`"Process.Run"` or `"Process.Shell"`).
  pub shard: &'static str,
  /// Executable path or name.
  pub program: String,
  /// Arguments (not including `program`).
  pub args: Vec<String>,
  /// Verbatim trailing argument (`cmd.exe` `/S /C "..."` on Windows), if any.
  pub raw_tail: Option<String>,
  /// Resolved, existing working directory.
  pub cwd: PathBuf,
  /// Explicit environment variable overrides from `env:`.
  pub env: Vec<(String, String)>,
  /// Whether `clear-env: true` was requested.
  pub clear_env: bool,
  /// Stdin bytes, if input was String or Bytes.
  pub stdin: Option<Vec<u8>>,
  /// Configured execution timeout, if any.
  pub timeout: Option<Duration>,
  /// Combined stdout + stderr byte budget (`0` means unlimited).
  pub max_output: usize,
  /// Whether `stream: true` was requested.
  pub stream: bool,
  /// Effective sandbox policy (intersection of root `ProcessSandbox` and shard
  /// `sandbox:` parameter), or `None` when unconfined.
  pub sandbox: Option<SandboxPolicy>,
}

/// Output produced directly by a [`ProcessHost`] when handling a one-shot
/// process itself (e.g. remote execution or a guest VM).
#[derive(Clone, Debug)]
pub struct ProcessOutput {
  /// Exit status (`0` for normal success; negative `-signal` on Unix signals).
  pub status: i64,
  /// Whether the process succeeded (normally `status == 0`).
  pub ok: bool,
  pub stdout: Vec<u8>,
  pub stderr: Vec<u8>,
}

impl ProcessOutput {
  /// Convenience constructor for a normal exit code (`ok` is `status == 0`).
  pub fn exited(status: i64, stdout: Vec<u8>, stderr: Vec<u8>) -> ProcessOutput {
    ProcessOutput {
      status,
      ok: status == 0,
      stdout,
      stderr,
    }
  }
}

/// How the host directs `Process.Run` or `Process.Shell` to proceed.
pub enum ProcessDecision {
  /// Execute locally as requested (applying built-in OS sandboxing when
  /// `request.sandbox` is `Some`).
  Allow,
  /// Execute locally with host-rewritten command details.
  ///
  /// Set `apply_builtin_sandbox: false` when the rewritten command already
  /// enforces `request.sandbox` (for example a host-managed sandbox wrapper or
  /// `posix_spawn` helper); set `true` to still apply `otter-shell`'s built-in
  /// OS sandbox on top.
  Rewrite {
    program: String,
    args: Vec<String>,
    raw_tail: Option<String>,
    env: Option<Vec<(String, String)>>,
    cwd: Option<PathBuf>,
    apply_builtin_sandbox: bool,
  },
  /// The host executed the process directly and provides its result.
  Handled(ProcessOutput),
  /// Refuse execution with a human-readable reason (fails shard activation).
  Deny(String),
}

/// Resolved interactive shell invocation passed to
/// [`ProcessHost::prepare_shell`], after argument validation, `FsAccess`
/// working-directory resolution, and `ProcessSandbox` intersection.
#[cfg(feature = "pty")]
#[derive(Clone, Debug)]
pub struct ShellRequest {
  /// Shell program (explicit `shell:` parameter or platform default).
  pub program: String,
  /// Shell arguments (explicit `args:` parameter or dialect defaults).
  pub args: Vec<String>,
  /// Shell dialect detected from the requested `program`.
  pub dialect: Dialect,
  /// Resolved, existing working directory.
  pub cwd: PathBuf,
  /// Environment overrides (including session defaults such as `TERM=dumb` and
  /// `PAGER=cat`).
  pub env: Vec<(String, String)>,
  /// Terminal rows.
  pub rows: u16,
  /// Terminal columns.
  pub cols: u16,
  /// Startup prompt timeout.
  pub timeout: Duration,
  /// Effective sandbox policy (intersection of root `ProcessSandbox` and shard
  /// `sandbox:` parameter), or `None` when unconfined.
  pub sandbox: Option<SandboxPolicy>,
}

/// How the host directs `Shell.Open` to proceed.
#[cfg(feature = "pty")]
pub enum ShellDecision {
  /// Open a local PTY as requested (applying built-in OS sandboxing when
  /// `request.sandbox` is `Some`).
  Allow,
  /// Open a local PTY with host-rewritten command details.
  ///
  /// When `dialect` is `None`, the original `request.dialect` is preserved so
  /// wrapping the shell in a host sandbox launcher keeps its protocol dialect.
  /// Set `apply_builtin_sandbox: false` when the wrapper already enforces
  /// `request.sandbox`.
  Rewrite {
    program: String,
    args: Vec<String>,
    dialect: Option<Dialect>,
    env: Option<Vec<(String, String)>>,
    cwd: Option<PathBuf>,
    apply_builtin_sandbox: bool,
  },
  /// Use a host-supplied [`ShellTransport`] (e.g. SSH, remote peer, guest VM).
  /// When `dialect` is `None`, `request.dialect` is used.
  Transport {
    transport: Arc<dyn ShellTransport>,
    dialect: Option<Dialect>,
  },
  /// Refuse opening the shell with a human-readable reason.
  Deny(String),
}

/// Host execution hook trait for `Process.Run`, `Process.Shell`, and
/// `Shell.Open`.
///
/// Both methods default to `Allow`, so a host only needs to override the
/// entry points it cares about. Futures are polled on `otter-io`'s Tokio
/// runtime and raced against `cancel` (which is also passed so the host can
/// abort approval prompts or remote work promptly on cancellation).
pub trait ProcessHost: Send + Sync + 'static {
  /// Intercepts `Process.Run` and `Process.Shell`.
  fn prepare_process<'a>(
    &'a self,
    _request: &'a ProcessRequest,
    _cancel: CancellationToken,
  ) -> BoxFuture<'a, Result<ProcessDecision, String>> {
    Box::pin(std::future::ready(Ok(ProcessDecision::Allow)))
  }

  /// Intercepts `Shell.Open`.
  #[cfg(feature = "pty")]
  fn prepare_shell<'a>(
    &'a self,
    _request: &'a ShellRequest,
    _cancel: CancellationToken,
  ) -> BoxFuture<'a, Result<ShellDecision, String>> {
    Box::pin(std::future::ready(Ok(ShellDecision::Allow)))
  }
}

/// Concrete service wrapper registered in `mesh.services_mut()` so shards can
/// look up any host's [`ProcessHost`] implementation by one `TypeId`.
#[derive(Clone)]
pub struct ProcessHostService {
  host: Arc<dyn ProcessHost>,
}

impl ProcessHostService {
  /// Wraps a [`ProcessHost`] implementation for `Services::insert`.
  pub fn new(host: impl ProcessHost) -> ProcessHostService {
    ProcessHostService {
      host: Arc::new(host),
    }
  }

  /// Wraps an already-shared [`ProcessHost`] trait object.
  pub fn from_arc(host: Arc<dyn ProcessHost>) -> ProcessHostService {
    ProcessHostService { host }
  }

  /// The underlying host hook.
  pub fn host(&self) -> &Arc<dyn ProcessHost> {
    &self.host
  }

  /// Looks up the mesh's registered [`ProcessHost`], if any.
  pub fn of(services: &Services) -> Option<Arc<dyn ProcessHost>> {
    services
      .get::<ProcessHostService>()
      .map(|svc| Arc::clone(&svc.host))
  }
}
