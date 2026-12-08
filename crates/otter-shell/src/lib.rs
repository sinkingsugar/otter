//! Otter process execution ([`process`]), OS sandboxing ([`sandbox`]), host
//! execution hooks ([`host`]), and persistent interactive PTY shell sessions
//! (`session`, enabled by the default `pty` feature). Native only (tested on
//! Unix; Windows paths compile for `cmd.exe`/PowerShell/ConPTY and are not yet
//! covered by CI; mobile Apple targets compile without local process spawning
//! so hosts can back `Process.*` and `Shell.*` via [`ProcessHost`]).
//!
//! Kept separate from `otter-io` so hosts that register HTTP and filesystem
//! shards do not implicitly grant arbitrary command execution.
//!
//! Working directory resolution respects the mesh's `FsAccess` service when
//! present (defaulting to `FsAccess::root()` when confined, and validating
//! explicit `cwd` paths against it). OS confinement of spawned children is
//! governed by the mesh's [`ProcessSandbox`] service and each shard's optional
//! `sandbox:` parameter (plus the one-way `Process.Sandbox` ratchet shard).

mod common;
pub mod host;
pub mod process;
pub mod sandbox;
#[cfg(feature = "pty")]
pub mod session;

pub use common::wait_for_cleanup;
pub use host::{
  BoxFuture, ProcessDecision, ProcessHost, ProcessHostService, ProcessOutput, ProcessRequest,
};
#[cfg(feature = "pty")]
pub use host::{ShellDecision, ShellRequest};
pub use sandbox::{
  ProcessSandbox, SandboxPolicy, os_network_sandbox_supported, os_sandbox_supported,
};

/// The one-shot `Process.*` shards (including `Process.Sandbox`).
pub static PROCESS_CATALOG: &[&otter_core::ShardType] = process::CATALOG;

/// The persistent PTY `Shell.*` shards.
#[cfg(feature = "pty")]
pub static SHELL_CATALOG: &[&otter_core::ShardType] = session::CATALOG;

/// Object types defined by this crate (`Shell.Session`), for
/// [`otter_core::Catalog::with_objects`].
#[cfg(feature = "pty")]
pub static OBJECTS: &[&otter_core::object::ObjectType] = session::OBJECTS;

/// Empty object list when the `pty` feature is off.
#[cfg(not(feature = "pty"))]
pub static OBJECTS: &[&otter_core::object::ObjectType] = &[];

/// Every shard type in this crate, for building an `otter_core::Catalog`.
pub static CATALOG: &[&otter_core::ShardType] = &[
  &process::RUN,
  &process::SHELL,
  &process::ENV,
  &process::CWD,
  &process::WHICH,
  &sandbox::SANDBOX,
  #[cfg(feature = "pty")]
  &session::OPEN,
  #[cfg(feature = "pty")]
  &session::EXEC,
  #[cfg(feature = "pty")]
  &session::SEND,
  #[cfg(feature = "pty")]
  &session::WAIT_FOR,
  #[cfg(feature = "pty")]
  &session::READ,
  #[cfg(feature = "pty")]
  &session::WRITE,
  #[cfg(feature = "pty")]
  &session::RESIZE,
  #[cfg(feature = "pty")]
  &session::IS_ALIVE,
  #[cfg(feature = "pty")]
  &session::CLOSE,
];
