//! Otter process execution ([`process`]) and persistent interactive PTY shell
//! sessions (`session`, enabled by the default `pty` feature). Native only
//! (tested on Unix; Windows paths compile for `cmd.exe`/PowerShell/ConPTY and
//! are not yet covered by CI).
//!
//! Kept separate from `otter-io` so hosts that register HTTP and filesystem
//! shards do not implicitly grant arbitrary command execution.
//!
//! Working directory resolution respects the mesh's `FsAccess` service when
//! present (defaulting to `FsAccess::root()` when confined, and validating
//! explicit `cwd` paths against it). Note that `FsAccess` only governs the
//! working directory chosen for the child; it does not OS-sandbox what an
//! executed program can read or write.

mod common;
pub mod process;
#[cfg(feature = "pty")]
pub mod session;

pub use common::wait_for_cleanup;

/// The one-shot `Process.*` shards.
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
