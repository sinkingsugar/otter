//! Process sandboxing policy ([`SandboxPolicy`], [`ProcessSandbox`]), the
//! shared `sandbox` shard parameter, the one-way `Process.Sandbox` ratchet
//! shard, and built-in OS enforcement (Linux Landlock and macOS Seatbelt).
//!
//! **Zero overhead when unused.** When no root [`ProcessSandbox`] is active on
//! the mesh and a shard omits `sandbox:`, no path resolution, profile building,
//! or OS sandbox setup runs.
//!
//! **Monotonic confinement (intersection).** When a host or an earlier
//! `Process.Sandbox` call sets a root policy on the mesh, every subsequent
//! `Process.Run`, `Process.Shell`, and `Shell.Open` in that mesh (including
//! `@include`d scripts and spawned sub-wires) runs under the intersection of
//! the root policy and its own `sandbox:` parameter. A shard or later
//! `Process.Sandbox` call can only tighten (narrow writable paths, add
//! `deny-read` paths, switch to `read-only: true`, disable `network`); trying
//! to widen or pass `sandbox: false` fails at activation.
//!
//! **Fail closed.** If an effective sandbox policy is active and the current
//! platform or kernel cannot enforce every requested restriction (for example
//! Linux without Landlock, `network: false` on Landlock ABI < 4, macOS without
//! `/usr/bin/sandbox-exec`, or an unsupported OS), execution fails with a clear
//! error rather than running unconfined.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use otter_core::compose::ComposeCtx;
use otter_core::describe::{
  DefaultValue, Forms, InputDesc, OutputDesc, ParamDecl, Params, Requirement, ShardDesc, Targets,
  TypeName,
};
use otter_core::diagnostic::{Diagnostic, Phase};
use otter_core::fs_access::{FsAccess, canonical_prefix, normalize};
use otter_core::instance::{InstanceCtx, LeafCtx};
use otter_core::service::Services;
use otter_core::shard::Flow;
use otter_core::shards::Operand;
use otter_core::shards::leaf::{LeafShard, leaf_type};
use otter_core::signature::{Effects, Lifetime};
use otter_core::{Args, Composed, Error, Result, ShardType, Var, shard_doc};

use crate::common::resolve_cwd;

const SANDBOX_TYPES: &[TypeName] = &[TypeName::Bool, TypeName::Table];
const OPERAND: Forms = Forms::LITERAL.or(Forms::VARIABLE);

/// Shared `sandbox` parameter declaration for `Process.Run`, `Process.Shell`,
/// and `Shell.Open`.
pub const SANDBOX_PARAM: ParamDecl = ParamDecl::new(
  "sandbox",
  shard_doc!(
    "OS sandbox confinement for the child process: `true` confines writes to the resolved working directory; `false` runs unconfined only when no root `ProcessSandbox` policy is active; or a table `{write: [String] read-only: Bool deny-read: [String] network: Bool}`. When a root `ProcessSandbox` is active on the mesh, the effective policy is their intersection and widening or disabling fails at activation."
  ),
  OPERAND,
  SANDBOX_TYPES,
  Requirement::Optional,
);

/// A resolved, canonical OS sandbox policy for one child process or a mesh's
/// root policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SandboxPolicy {
  /// Canonical paths the child is allowed to write to (empty when `read_only`).
  pub write: Vec<PathBuf>,
  /// Blocks all filesystem writes outside standard devices (e.g. `/dev/null`,
  /// `/dev/tty`, `/dev/ptmx`).
  pub read_only: bool,
  /// Canonical paths blocked from reading (files or directory subtrees).
  pub deny_read: Vec<PathBuf>,
  /// Whether network access is allowed (`false` denies network access).
  pub network: bool,
}

impl SandboxPolicy {
  /// Confines writes to `dir` (resolved to a canonical path), allowing reads
  /// everywhere and network access.
  pub fn within(dir: impl AsRef<Path>) -> std::io::Result<SandboxPolicy> {
    let canonical = canonical_existing_or_prefix(dir.as_ref())?;
    Ok(SandboxPolicy {
      write: vec![canonical],
      read_only: false,
      deny_read: Vec::new(),
      network: true,
    })
  }

  /// Blocks all filesystem writes outside standard devices; reads and network
  /// stay allowed unless further tightened.
  pub fn read_only() -> SandboxPolicy {
    SandboxPolicy {
      write: Vec::new(),
      read_only: true,
      deny_read: Vec::new(),
      network: true,
    }
  }

  /// Adds a writable path (canonicalized). Clears `read_only` only if called
  /// while building a fresh policy; fails if `read_only` is already `true`.
  pub fn allow_write(mut self, path: impl AsRef<Path>) -> std::io::Result<SandboxPolicy> {
    if self.read_only {
      return Err(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        "cannot add a write path to a read-only SandboxPolicy",
      ));
    }
    let canonical = canonical_existing_or_prefix(path.as_ref())?;
    if !self.write.contains(&canonical) {
      self.write.push(canonical);
    }
    Ok(self)
  }

  /// Blocks reading `path` (canonicalized, with `~` expanded).
  pub fn deny_read(mut self, path: impl AsRef<Path>) -> std::io::Result<SandboxPolicy> {
    let raw = path.as_ref().to_string_lossy();
    let expanded =
      expand_tilde(&raw).map_err(|m| std::io::Error::new(std::io::ErrorKind::InvalidInput, m))?;
    let canonical = canonical_for_deny(&expanded)?;
    if !self.deny_read.contains(&canonical) {
      self.deny_read.push(canonical);
    }
    Ok(self)
  }

  /// Enables or disables network access.
  pub fn with_network(mut self, allow: bool) -> SandboxPolicy {
    self.network = allow;
    self
  }

  /// Disables network access (`network = false`).
  pub fn no_network(mut self) -> SandboxPolicy {
    self.network = false;
    self
  }

  /// Whether all filesystem writes (outside standard devices) are blocked.
  pub fn is_read_only(&self) -> bool {
    self.read_only || self.write.is_empty()
  }

  /// Intersects `self` (the stricter/existing root policy) with `tighter`
  /// (a candidate policy), succeeding only when `tighter` does not widen any
  /// dimension of `self`.
  pub fn tighten_with(
    &self,
    tighter: &SandboxPolicy,
  ) -> std::result::Result<SandboxPolicy, String> {
    if self.read_only && !tighter.read_only {
      return Err("cannot loosen read-only sandbox policy to writable".into());
    }
    if !self.network && tighter.network {
      return Err("cannot re-enable network access under a no-network sandbox policy".into());
    }
    let eff_read_only = self.read_only || tighter.read_only;
    let eff_write = if eff_read_only {
      Vec::new()
    } else {
      for path in &tighter.write {
        if !path_covered_by(path, &self.write) {
          return Err(format!(
            "sandbox write path {} is outside the active root ProcessSandbox policy",
            path.display()
          ));
        }
      }
      dedup_paths(tighter.write.clone())
    };
    let mut deny_read = self.deny_read.clone();
    for path in &tighter.deny_read {
      if !deny_read.contains(path) {
        deny_read.push(path.clone());
      }
    }
    Ok(SandboxPolicy {
      write: eff_write,
      read_only: eff_read_only,
      deny_read,
      network: self.network && tighter.network,
    })
  }
}

/// Root-level mesh service (peer of [`FsAccess`]) governing OS sandboxing for
/// every `Process.Run`, `Process.Shell`, and `Shell.Open` in the mesh.
///
/// Insert into `mesh.services_mut()` before running:
/// - [`ProcessSandbox::within`], [`ProcessSandbox::read_only`], or
///   [`ProcessSandbox::from_policy`] enforces a root policy immediately on
///   every process/shell shard in the mesh, even when the shard omits `sandbox:`.
/// - [`ProcessSandbox::unconfined`] starts with no active policy (zero
///   overhead) while providing the mesh's one-way ratchet slot so an entry
///   script can call `Process.Sandbox(...)` to confine all subsequent calls
///   and included scripts.
///
/// Cloning a `ProcessSandbox` snapshots its current policy into an independent
/// ratchet so reusing a template across separate meshes does not leak in-script
/// `Process.Sandbox` tightenings from one mesh to another. Within a single mesh
/// (including preserving reloads and spawned sub-wires), `Services` shares one
/// `Arc<ProcessSandbox>`.
pub struct ProcessSandbox {
  policy: RwLock<Option<SandboxPolicy>>,
}

impl Default for ProcessSandbox {
  fn default() -> ProcessSandbox {
    ProcessSandbox::unconfined()
  }
}

impl Clone for ProcessSandbox {
  fn clone(&self) -> ProcessSandbox {
    ProcessSandbox {
      policy: RwLock::new(self.policy()),
    }
  }
}

impl std::fmt::Debug for ProcessSandbox {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.debug_struct("ProcessSandbox")
      .field("policy", &self.policy())
      .finish()
  }
}

impl ProcessSandbox {
  /// Starts unconfined (no active root policy), allowing in-script
  /// `Process.Sandbox(...)` calls to ratchet confinement on this mesh.
  pub fn unconfined() -> ProcessSandbox {
    ProcessSandbox {
      policy: RwLock::new(None),
    }
  }

  /// Enforces a root policy confining writes to `dir`.
  pub fn within(dir: impl AsRef<Path>) -> std::io::Result<ProcessSandbox> {
    Ok(ProcessSandbox::from_policy(SandboxPolicy::within(dir)?))
  }

  /// Enforces a read-only root policy (blocks all writes outside standard
  /// devices).
  pub fn read_only() -> ProcessSandbox {
    ProcessSandbox::from_policy(SandboxPolicy::read_only())
  }

  /// Enforces the given [`SandboxPolicy`] as the mesh's root policy.
  pub fn from_policy(policy: SandboxPolicy) -> ProcessSandbox {
    ProcessSandbox {
      policy: RwLock::new(Some(policy)),
    }
  }

  /// Returns a snapshot of the currently active root policy, or `None` when
  /// unconfined.
  pub fn policy(&self) -> Option<SandboxPolicy> {
    self
      .policy
      .read()
      .unwrap_or_else(|e| e.into_inner())
      .clone()
  }

  /// Whether a root sandbox policy is currently active.
  pub fn is_active(&self) -> bool {
    self
      .policy
      .read()
      .unwrap_or_else(|e| e.into_inner())
      .is_some()
  }

  /// One-way ratchet: sets the root policy when unconfined, or tightens it
  /// against the existing root policy. Fails without changing the policy if
  /// `request` would widen or disable an active policy.
  pub fn tighten_with_policy(&self, policy: SandboxPolicy) -> std::result::Result<(), String> {
    let mut guard = self.policy.write().unwrap_or_else(|e| e.into_inner());
    match guard.as_ref() {
      None => {
        *guard = Some(policy);
        Ok(())
      }
      Some(existing) => {
        let next = existing.tighten_with(&policy)?;
        *guard = Some(next);
        Ok(())
      }
    }
  }

  /// Applies a parsed shard/script [`SandboxSpec`] as a one-way ratchet on
  /// this mesh's root policy.
  pub(crate) fn ratchet(
    &self,
    spec: &SandboxSpec,
    access: &FsAccess,
    cwd: &Path,
  ) -> std::result::Result<(), String> {
    let mut guard = self.policy.write().unwrap_or_else(|e| e.into_inner());
    let next = resolve_effective_policy(guard.as_ref(), Some(spec), access, cwd)?;
    if let Some(policy) = next {
      *guard = Some(policy);
    }
    Ok(())
  }

  /// Looks up the mesh's [`ProcessSandbox`] service, if registered.
  pub fn of(services: &Services) -> Option<Arc<ProcessSandbox>> {
    services.get_arc::<ProcessSandbox>()
  }
}

// --- Parsed shard `sandbox:` parameter ---

/// Parsed table form of the `sandbox:` parameter (before path resolution).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SandboxTable {
  pub(crate) write: Option<Vec<String>>,
  pub(crate) read_only: Option<bool>,
  pub(crate) deny_read: Vec<String>,
  pub(crate) network: Option<bool>,
}

/// Parsed value of a `sandbox:` parameter or `Process.Sandbox(...)` argument.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SandboxSpec {
  /// `sandbox: false`
  Disabled,
  /// `sandbox: true`
  Default,
  /// `sandbox: { ... }`
  Table(SandboxTable),
}

/// Compiled form of an optional `sandbox:` operand.
pub(crate) enum CompiledSandbox {
  Const(SandboxSpec),
  Bound(Operand),
}

fn compose_error(
  args: &Args,
  shard: &str,
  param: &str,
  code: &'static str,
  message: String,
) -> Error {
  Error::Diagnostic(Box::new(
    Diagnostic::new(Phase::Compose, "compose-error", code, message)
      .shard(shard)
      .param(param, Some(args.param_index(param))),
  ))
}

/// Validates and parses a `Var` (`Bool` or `Table`) into a [`SandboxSpec`].
pub(crate) fn parse_sandbox_var(value: &Var) -> std::result::Result<SandboxSpec, String> {
  match value {
    Var::Bool(false) => Ok(SandboxSpec::Disabled),
    Var::Bool(true) => Ok(SandboxSpec::Default),
    Var::Table(table) => {
      let mut out = SandboxTable::default();
      for (key, val) in table.iter() {
        match key {
          "write" => {
            out.write = Some(parse_path_seq(val, "write")?);
          }
          "read-only" => match val {
            Var::Bool(b) => out.read_only = Some(*b),
            other => {
              return Err(format!(
                "sandbox.read-only must be a Bool, got {}",
                other.type_of()
              ));
            }
          },
          "deny-read" => {
            out.deny_read = parse_path_seq(val, "deny-read")?;
          }
          "network" => match val {
            Var::Bool(b) => out.network = Some(*b),
            other => {
              return Err(format!(
                "sandbox.network must be a Bool, got {}",
                other.type_of()
              ));
            }
          },
          unknown => {
            return Err(format!(
              "unknown sandbox option {unknown:?}; expected write, read-only, deny-read or network"
            ));
          }
        }
      }
      if out.read_only == Some(true) && out.write.as_ref().is_some_and(|w| !w.is_empty()) {
        return Err("sandbox.read-only: true cannot be combined with non-empty write paths".into());
      }
      Ok(SandboxSpec::Table(out))
    }
    other => Err(format!(
      "sandbox must be a Bool or Table, got {}",
      other.type_of()
    )),
  }
}

fn parse_path_seq(value: &Var, field: &str) -> std::result::Result<Vec<String>, String> {
  let Some(items) = value.as_seq() else {
    return Err(format!(
      "sandbox.{field} must be a sequence of Strings, got {}",
      value.type_of()
    ));
  };
  let mut paths = Vec::with_capacity(items.len());
  for item in items {
    let Some(text) = item.as_str() else {
      return Err(format!(
        "sandbox.{field} entries must be Strings, got {}",
        item.type_of()
      ));
    };
    if text.is_empty() || text.contains('\0') {
      return Err(format!(
        "sandbox.{field} entries must be non-empty paths without NUL"
      ));
    }
    paths.push(text.to_string());
  }
  Ok(paths)
}

/// Composes an optional `sandbox` parameter on `Process.Run`, `Process.Shell`, or
/// `Shell.Open`.
pub(crate) fn compose_optional_sandbox(
  args: &Args,
  shard: &'static str,
  ctx: &mut ComposeCtx<'_>,
) -> Result<Option<CompiledSandbox>> {
  match Operand::compose_optional_arg(args, "sandbox", shard, ctx)? {
    None => Ok(None),
    Some((Operand::Const(value), _)) => {
      let spec = parse_sandbox_var(&value)
        .map_err(|m| compose_error(args, shard, "sandbox", "invalid-argument-value", m))?;
      Ok(Some(CompiledSandbox::Const(spec)))
    }
    Some((op, _)) => Ok(Some(CompiledSandbox::Bound(op))),
  }
}

/// Reads a compiled optional `sandbox` operand at activation.
pub(crate) fn eval_optional_sandbox(
  compiled: Option<&CompiledSandbox>,
  ctx: &impl LeafCtx,
  shard: &str,
) -> Result<Option<SandboxSpec>> {
  match compiled {
    None => Ok(None),
    Some(CompiledSandbox::Const(spec)) => Ok(Some(spec.clone())),
    Some(CompiledSandbox::Bound(op)) => {
      let spec =
        parse_sandbox_var(&op.get(ctx)).map_err(|m| Error::Activation(format!("{shard}: {m}")))?;
      Ok(Some(spec))
    }
  }
}

/// Fast-path activation check (touches no filesystem) that immediately rejects
/// non-path widening attempts (`sandbox: false`, `read-only: false`,
/// `network: true`, or non-empty `write` under a read-only root policy).
pub(crate) fn precheck_sandbox(
  root: Option<&SandboxPolicy>,
  shard_spec: Option<&SandboxSpec>,
  shard: &str,
) -> Result<()> {
  let Some(root) = root else {
    return Ok(());
  };
  let Some(spec) = shard_spec else {
    return Ok(());
  };
  let fail = |msg: &str| Error::Activation(format!("{shard}: {msg}"));
  match spec {
    SandboxSpec::Disabled => Err(fail(
      "sandbox: false is not allowed while a root ProcessSandbox policy is active",
    )),
    SandboxSpec::Default => Ok(()),
    SandboxSpec::Table(t) => {
      if root.read_only && t.read_only == Some(false) {
        return Err(fail(
          "sandbox.read-only: false cannot widen a read-only root ProcessSandbox policy",
        ));
      }
      if root.read_only && t.write.as_ref().is_some_and(|w| !w.is_empty()) {
        return Err(fail(
          "sandbox.write cannot grant write paths under a read-only root ProcessSandbox policy",
        ));
      }
      if !root.network && t.network == Some(true) {
        return Err(fail(
          "sandbox.network: true cannot widen a no-network root ProcessSandbox policy",
        ));
      }
      Ok(())
    }
  }
}

/// Resolves and intersects an optional root [`SandboxPolicy`] with an optional
/// shard [`SandboxSpec`]. Touches the filesystem to canonicalize paths; call on
/// a blocking pool (or in `Process.Sandbox`).
pub(crate) fn resolve_effective_policy(
  root: Option<&SandboxPolicy>,
  shard_spec: Option<&SandboxSpec>,
  access: &FsAccess,
  cwd: &Path,
) -> std::result::Result<Option<SandboxPolicy>, String> {
  match (root, shard_spec) {
    (None, None) | (None, Some(SandboxSpec::Disabled)) => Ok(None),
    (Some(_), Some(SandboxSpec::Disabled)) => {
      Err("sandbox: false is not allowed while a root ProcessSandbox policy is active".into())
    }
    (Some(r), None) => Ok(Some(r.clone())),
    (None, Some(SandboxSpec::Default)) => {
      if access.is_read_only() {
        return Ok(Some(SandboxPolicy::read_only()));
      }
      let canonical_cwd = canonical_existing_or_prefix(cwd)
        .map_err(|e| format!("sandbox write path {}: {e}", cwd.display()))?;
      Ok(Some(SandboxPolicy {
        write: vec![canonical_cwd],
        read_only: false,
        deny_read: Vec::new(),
        network: true,
      }))
    }
    (Some(r), Some(SandboxSpec::Default)) => {
      if r.is_read_only() {
        return Ok(Some(r.clone()));
      }
      let canonical_cwd = canonical_existing_or_prefix(cwd)
        .map_err(|e| format!("sandbox write path {}: {e}", cwd.display()))?;
      // Intersection of root's writable set with `[cwd]`:
      // - if `cwd` lies under one of `r.write`, confine writes to `[cwd]`;
      // - otherwise keep only any `r.write` entries that lie under `cwd`
      //   (which is empty when disjoint, strictly tighter than both).
      let write = if path_covered_by(&canonical_cwd, &r.write) {
        vec![canonical_cwd]
      } else {
        r.write
          .iter()
          .filter(|p| p.starts_with(&canonical_cwd))
          .cloned()
          .collect()
      };
      Ok(Some(SandboxPolicy {
        write,
        read_only: r.read_only,
        deny_read: r.deny_read.clone(),
        network: r.network,
      }))
    }
    (None, Some(SandboxSpec::Table(t))) => {
      let read_only = t.read_only.unwrap_or(false);
      if read_only && t.write.as_ref().is_some_and(|w| !w.is_empty()) {
        return Err("sandbox.read-only: true cannot be combined with non-empty write paths".into());
      }
      let write = if read_only {
        Vec::new()
      } else {
        match &t.write {
          Some(paths) => resolve_write_paths(paths, access, cwd)?,
          None => {
            if access.is_read_only() {
              Vec::new()
            } else {
              vec![
                canonical_existing_or_prefix(cwd)
                  .map_err(|e| format!("sandbox write path {}: {e}", cwd.display()))?,
              ]
            }
          }
        }
      };
      let deny_read = resolve_deny_read_paths(&t.deny_read, cwd)?;
      Ok(Some(SandboxPolicy {
        write: dedup_paths(write),
        read_only,
        deny_read: dedup_paths(deny_read),
        network: t.network.unwrap_or(true),
      }))
    }
    (Some(r), Some(SandboxSpec::Table(t))) => {
      if r.read_only && t.read_only == Some(false) {
        return Err(
          "sandbox.read-only: false cannot widen a read-only root ProcessSandbox policy".into(),
        );
      }
      if t.read_only == Some(true) && t.write.as_ref().is_some_and(|w| !w.is_empty()) {
        return Err("sandbox.read-only: true cannot be combined with non-empty write paths".into());
      }
      if !r.network && t.network == Some(true) {
        return Err(
          "sandbox.network: true cannot widen a no-network root ProcessSandbox policy".into(),
        );
      }
      let eff_read_only = r.read_only || t.read_only.unwrap_or(false);
      let eff_write = match &t.write {
        Some(paths) => {
          if r.read_only && !paths.is_empty() {
            return Err(
              "sandbox.write cannot grant write paths under a read-only root ProcessSandbox policy"
                .into(),
            );
          }
          let resolved = resolve_write_paths(paths, access, cwd)?;
          for p in &resolved {
            if !path_covered_by(p, &r.write) {
              return Err(format!(
                "sandbox write path {} is outside the active root ProcessSandbox policy",
                p.display()
              ));
            }
          }
          if eff_read_only {
            Vec::new()
          } else {
            dedup_paths(resolved)
          }
        }
        None => {
          if eff_read_only {
            Vec::new()
          } else {
            r.write.clone()
          }
        }
      };
      let mut eff_deny_read = r.deny_read.clone();
      for p in resolve_deny_read_paths(&t.deny_read, cwd)? {
        if !eff_deny_read.contains(&p) {
          eff_deny_read.push(p);
        }
      }
      Ok(Some(SandboxPolicy {
        write: eff_write,
        read_only: eff_read_only,
        deny_read: eff_deny_read,
        network: r.network && t.network.unwrap_or(true),
      }))
    }
  }
}

fn expand_tilde(raw: &str) -> std::result::Result<PathBuf, String> {
  if raw.is_empty() || raw.contains('\0') {
    return Err("sandbox path must be non-empty without NUL".into());
  }
  if raw == "~" || raw.starts_with("~/") || (cfg!(windows) && raw.starts_with("~\\")) {
    let home = home_dir().ok_or_else(|| {
      format!("cannot expand `~` in sandbox path {raw:?}: HOME directory is not set")
    })?;
    if raw == "~" {
      return Ok(home);
    }
    return Ok(home.join(&raw[2..]));
  }
  Ok(PathBuf::from(raw))
}

fn home_dir() -> Option<PathBuf> {
  #[cfg(windows)]
  let var = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
  #[cfg(not(windows))]
  let var = std::env::var_os("HOME");
  var.filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn canonical_existing_or_prefix(path: &Path) -> std::io::Result<PathBuf> {
  let abs = if path.is_absolute() {
    normalize(path)
  } else {
    normalize(&std::env::current_dir()?.join(path))
  };
  canonical_prefix(&abs)
}

fn canonical_for_deny(path: &Path) -> std::io::Result<PathBuf> {
  let abs = if path.is_absolute() {
    normalize(path)
  } else {
    normalize(&std::env::current_dir()?.join(path))
  };
  match canonical_prefix(&abs) {
    Ok(p) => Ok(p),
    // If an ancestor is unreadable/inaccessible, keep the normalized absolute path.
    Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Ok(abs),
    Err(e) => Err(e),
  }
}

fn resolve_write_paths(
  raw_paths: &[String],
  access: &FsAccess,
  cwd: &Path,
) -> std::result::Result<Vec<PathBuf>, String> {
  if !raw_paths.is_empty() && access.is_read_only() {
    return Err("sandbox.write is not allowed when FsAccess is read-only".into());
  }
  let mut out = Vec::with_capacity(raw_paths.len());
  for raw in raw_paths {
    let expanded = expand_tilde(raw)?;
    let candidate = if expanded.is_absolute() {
      expanded
    } else {
      cwd.join(&expanded)
    };
    // Validate against FsAccess. Pass `write = false` so the FsAccess root
    // directory itself (`.`) is allowed as a sandbox write directory (FsAccess
    // rejects `write = true` on the root itself to guard `FS.RemoveAll`).
    // Then verify the resolved path still lies under `access.root()` when
    // confined so read-only `grant_read` paths can never become writable.
    let resolved = access
      .resolve(&candidate, false)
      .map_err(|e| format!("sandbox write path {raw:?}: {e}"))?;
    if let Some(root) = access.root()
      && !resolved.starts_with(root)
    {
      return Err(format!(
        "sandbox write path {raw:?} is outside the allowed FsAccess directory"
      ));
    }
    let canonical = canonical_existing_or_prefix(&resolved)
      .map_err(|e| format!("sandbox write path {raw:?}: {e}"))?;
    if let Some(root) = access.root()
      && !canonical.starts_with(root)
    {
      return Err(format!(
        "sandbox write path {raw:?} resolves outside the allowed FsAccess directory"
      ));
    }
    out.push(canonical);
  }
  Ok(out)
}

fn resolve_deny_read_paths(
  raw_paths: &[String],
  cwd: &Path,
) -> std::result::Result<Vec<PathBuf>, String> {
  let mut out = Vec::with_capacity(raw_paths.len());
  for raw in raw_paths {
    let expanded = expand_tilde(raw)?;
    let abs = if expanded.is_absolute() {
      normalize(&expanded)
    } else {
      normalize(&cwd.join(&expanded))
    };
    let canonical = match canonical_prefix(&abs) {
      Ok(p) => p,
      Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => abs,
      Err(e) => return Err(format!("sandbox deny-read path {raw:?}: {e}")),
    };
    out.push(canonical);
  }
  Ok(out)
}

fn path_covered_by(path: &Path, allowed: &[PathBuf]) -> bool {
  allowed.iter().any(|root| path.starts_with(root))
}

fn dedup_paths(paths: Vec<PathBuf>) -> Vec<PathBuf> {
  let mut out = Vec::with_capacity(paths.len());
  for p in paths {
    if !out.contains(&p) {
      out.push(p);
    }
  }
  out
}

// --- Process.Sandbox one-way ratchet shard ---

static SANDBOX_SHARD_PARAMS: &[ParamDecl] = &[ParamDecl::new(
  "policy",
  shard_doc!(
    "Sandbox policy to enforce on this mesh: `true` (default) confines writes to the mesh's working directory (`FsAccess::root()` or process cwd); `false` is a no-op when no root policy is active and fails otherwise; or a table `{write: [String] read-only: Bool deny-read: [String] network: Bool}`."
  ),
  OPERAND,
  SANDBOX_TYPES,
  Requirement::Default(DefaultValue::Bool(true)),
)];

pub const SANDBOX_DESC: ShardDesc = ShardDesc {
  name: "Process.Sandbox",
  version: 1,
  summary: shard_doc!(
    "Sets or tightens the mesh's root ProcessSandbox policy for all subsequent Process.* and Shell.* calls."
  ),
  help: shard_doc!(
    "One-way confinement ratchet: applies to every subsequent `Process.Run`, `Process.Shell` and `Shell.Open` in the mesh (including `@include`d scripts and spawned sub-wires). Can only tighten an existing host or earlier script policy — attempting to widen writable paths, disable `read-only`, re-enable `network`, or pass `false` while active fails at activation. Requires a `ProcessSandbox` service on the mesh (inserted by `otter run` or the host). Passes its input through unchanged."
  ),
  params: Params::Declared(SANDBOX_SHARD_PARAMS),
  input: InputDesc::Any,
  output: OutputDesc::Passthrough,
  targets: Targets::NativeOnly,
  aliases: &[],
  effects: Effects::IO,
  lifetime: Lifetime::Stateless,
};

/// Compiled form of `Process.Sandbox`.
pub struct SandboxCompiled(CompiledSandbox);

/// `Process.Sandbox([policy])`.
pub struct Sandbox;

impl LeafShard for Sandbox {
  type Compiled = SandboxCompiled;
  type State = ();
  const DESC: ShardDesc = SANDBOX_DESC;

  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<SandboxCompiled>> {
    let shard = Self::DESC.name;
    let compiled = match Operand::compose_arg(args, "policy", shard, ctx)? {
      (Operand::Const(value), _) => CompiledSandbox::Const(
        parse_sandbox_var(&value)
          .map_err(|m| compose_error(args, shard, "policy", "invalid-argument-value", m))?,
      ),
      (op, _) => CompiledSandbox::Bound(op),
    };
    Ok(Composed {
      compiled: SandboxCompiled(compiled),
      output: ctx.input(),
    })
  }

  fn instantiate(_: &SandboxCompiled, _: &mut InstanceCtx) -> Result<()> {
    Ok(())
  }

  fn activate(
    compiled: &SandboxCompiled,
    _: &mut (),
    ctx: &mut impl LeafCtx,
    input: &Var,
  ) -> Result<Flow> {
    let shard = Self::DESC.name;
    let spec = match &compiled.0 {
      CompiledSandbox::Const(spec) => spec.clone(),
      CompiledSandbox::Bound(op) => {
        parse_sandbox_var(&op.get(ctx)).map_err(|m| Error::Activation(format!("{shard}: {m}")))?
      }
    };
    let Some(service) = ProcessSandbox::of(ctx.services()) else {
      return Err(Error::Activation(format!(
        "{shard}: no ProcessSandbox service is registered on this mesh; insert ProcessSandbox::unconfined() or a root policy into mesh.services_mut()"
      )));
    };
    let access = FsAccess::of(ctx.services());
    let cwd = resolve_cwd(&access, None).map_err(|m| Error::Activation(format!("{shard}: {m}")))?;
    service
      .ratchet(&spec, &access, &cwd)
      .map_err(|m| Error::Activation(format!("{shard}: {m}")))?;
    Ok(Flow::Next(input.clone()))
  }
}

pub static SANDBOX: ShardType = leaf_type::<Sandbox>();

// --- Platform capability probes ---

/// Whether built-in OS process sandboxing is available on this platform/kernel.
pub fn os_sandbox_supported() -> bool {
  #[cfg(target_os = "macos")]
  {
    Path::new("/usr/bin/sandbox-exec").is_file()
  }
  #[cfg(target_os = "linux")]
  {
    linux::landlock_abi().is_some()
  }
  #[cfg(not(any(target_os = "macos", target_os = "linux")))]
  {
    false
  }
}

/// Whether built-in OS network restriction (`network: false`) is available on
/// this platform/kernel.
pub fn os_network_sandbox_supported() -> bool {
  #[cfg(target_os = "macos")]
  {
    Path::new("/usr/bin/sandbox-exec").is_file()
  }
  #[cfg(target_os = "linux")]
  {
    linux::landlock_abi().is_some_and(|abi| abi >= 4)
  }
  #[cfg(not(any(target_os = "macos", target_os = "linux")))]
  {
    false
  }
}

// --- macOS Seatbelt backend ---

/// Builds a Seatbelt (SBPL) profile enforcing `policy` for `/usr/bin/sandbox-exec`.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn seatbelt_profile(policy: &SandboxPolicy) -> std::result::Result<String, String> {
  let mut out = String::from(
    "(version 1)\n\
     (allow default)\n\
     (deny file-write*)\n\
     (allow file-write*\n\
       (literal \"/dev/null\")\n\
       (literal \"/dev/zero\")\n\
       (literal \"/dev/tty\")\n\
       (literal \"/dev/ptmx\")\n\
       (literal \"/dev/dtracehelper\")\n\
       (regex #\"^/dev/ttys[0-9]+$\")\n\
       (regex #\"^/dev/pty[a-z][0-9a-f]$\")\n\
       (regex #\"^/dev/fd/[0-9]+$\"))\n",
  );
  if !policy.is_read_only() {
    for path in &policy.write {
      let escaped = escape_sbpl_path(path)?;
      out.push_str(&format!("(allow file-write* (subpath \"{escaped}\"))\n"));
    }
  }
  for path in &policy.deny_read {
    let escaped = escape_sbpl_path(path)?;
    out.push_str(&format!("(deny file-read* (subpath \"{escaped}\"))\n"));
  }
  if !policy.network {
    out.push_str("(deny network*)\n");
  }
  Ok(out)
}

#[cfg(any(target_os = "macos", test))]
fn escape_sbpl_path(path: &Path) -> std::result::Result<String, String> {
  let Some(text) = path.to_str() else {
    return Err(format!(
      "sandbox path {} is not valid UTF-8 for Seatbelt profile",
      path.display()
    ));
  };
  if text.contains('\0') || text.contains('\n') || text.contains('\r') {
    return Err(format!(
      "sandbox path {:?} contains control characters unsupported by Seatbelt",
      text
    ));
  }
  let mut escaped = String::with_capacity(text.len());
  for ch in text.chars() {
    match ch {
      '\\' => escaped.push_str("\\\\"),
      '"' => escaped.push_str("\\\""),
      other => escaped.push(other),
    }
  }
  Ok(escaped)
}

/// Rewrites `(program, args)` to execute under `/usr/bin/sandbox-exec -p <profile> -- ...`.
#[cfg(target_os = "macos")]
pub(crate) fn wrap_seatbelt(
  policy: &SandboxPolicy,
  program: &str,
  args: &[String],
) -> std::result::Result<(String, Vec<String>), String> {
  const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";
  if !Path::new(SANDBOX_EXEC).is_file() {
    return Err(format!(
      "macOS sandbox enforcement failed: {SANDBOX_EXEC} is not available"
    ));
  }
  let profile = seatbelt_profile(policy)?;
  let mut wrapped = Vec::with_capacity(args.len() + 4);
  wrapped.push("-p".to_string());
  wrapped.push(profile);
  wrapped.push("--".to_string());
  wrapped.push(program.to_string());
  wrapped.extend(args.iter().cloned());
  Ok((SANDBOX_EXEC.to_string(), wrapped))
}

// --- Linux Landlock backend ---

#[cfg(target_os = "linux")]
pub(crate) mod linux {
  use std::collections::HashSet;
  use std::ffi::CString;
  use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
  use std::os::unix::ffi::OsStrExt;
  use std::path::{Path, PathBuf};

  use super::SandboxPolicy;

  // Linux Landlock UAPI constants (<linux/landlock.h>).
  const LANDLOCK_CREATE_RULESET_VERSION: u32 = 1 << 0;
  const LANDLOCK_RULE_PATH_BENEATH: u32 = 1;

  const LANDLOCK_ACCESS_FS_EXECUTE: u64 = 1 << 0;
  const LANDLOCK_ACCESS_FS_WRITE_FILE: u64 = 1 << 1;
  const LANDLOCK_ACCESS_FS_READ_FILE: u64 = 1 << 2;
  const LANDLOCK_ACCESS_FS_READ_DIR: u64 = 1 << 3;
  const LANDLOCK_ACCESS_FS_REMOVE_DIR: u64 = 1 << 4;
  const LANDLOCK_ACCESS_FS_REMOVE_FILE: u64 = 1 << 5;
  const LANDLOCK_ACCESS_FS_MAKE_CHAR: u64 = 1 << 6;
  const LANDLOCK_ACCESS_FS_MAKE_DIR: u64 = 1 << 7;
  const LANDLOCK_ACCESS_FS_MAKE_REG: u64 = 1 << 8;
  const LANDLOCK_ACCESS_FS_MAKE_SOCK: u64 = 1 << 9;
  const LANDLOCK_ACCESS_FS_MAKE_FIFO: u64 = 1 << 10;
  const LANDLOCK_ACCESS_FS_MAKE_BLOCK: u64 = 1 << 11;
  const LANDLOCK_ACCESS_FS_MAKE_SYM: u64 = 1 << 12;
  const LANDLOCK_ACCESS_FS_REFER: u64 = 1 << 13;
  const LANDLOCK_ACCESS_FS_TRUNCATE: u64 = 1 << 14;

  const LANDLOCK_ACCESS_NET_BIND_TCP: u64 = 1 << 0;
  const LANDLOCK_ACCESS_NET_CONNECT_TCP: u64 = 1 << 1;

  const LANDLOCK_SCOPE_ABSTRACT_UNIX_SOCKET: u64 = 1 << 0;

  /// Access rights valid on non-directory file descriptors in Landlock.
  const FILE_ACCESS_MASK: u64 = LANDLOCK_ACCESS_FS_EXECUTE
    | LANDLOCK_ACCESS_FS_WRITE_FILE
    | LANDLOCK_ACCESS_FS_READ_FILE
    | LANDLOCK_ACCESS_FS_TRUNCATE;

  const READ_EXEC_ACCESS: u64 =
    LANDLOCK_ACCESS_FS_EXECUTE | LANDLOCK_ACCESS_FS_READ_FILE | LANDLOCK_ACCESS_FS_READ_DIR;

  const WRITE_ACCESS_V1: u64 = LANDLOCK_ACCESS_FS_WRITE_FILE
    | LANDLOCK_ACCESS_FS_REMOVE_DIR
    | LANDLOCK_ACCESS_FS_REMOVE_FILE
    | LANDLOCK_ACCESS_FS_MAKE_CHAR
    | LANDLOCK_ACCESS_FS_MAKE_DIR
    | LANDLOCK_ACCESS_FS_MAKE_REG
    | LANDLOCK_ACCESS_FS_MAKE_SOCK
    | LANDLOCK_ACCESS_FS_MAKE_FIFO
    | LANDLOCK_ACCESS_FS_MAKE_BLOCK
    | LANDLOCK_ACCESS_FS_MAKE_SYM;

  #[repr(C)]
  struct LandlockRulesetAttr {
    handled_access_fs: u64,
    handled_access_net: u64,
    scoped: u64,
  }

  #[repr(C, packed)]
  struct LandlockPathBeneathAttr {
    allowed_access: u64,
    parent_fd: i32,
  }

  /// Queries the running Linux kernel's highest supported Landlock ABI version,
  /// or `None` if Landlock is disabled or unsupported.
  pub(crate) fn landlock_abi() -> Option<u32> {
    // SAFETY: querying the Landlock ABI version passes null/0 and reads only
    // the returned integer version (or -1 on ENOSYS/EOPNOTSUPP).
    let version = unsafe {
      libc::syscall(
        libc::SYS_landlock_create_ruleset,
        std::ptr::null::<LandlockRulesetAttr>(),
        0usize,
        LANDLOCK_CREATE_RULESET_VERSION,
      )
    };
    if version >= 1 {
      Some(version as u32)
    } else {
      None
    }
  }

  fn write_access_for_abi(abi: u32) -> u64 {
    let mut mask = WRITE_ACCESS_V1;
    if abi >= 2 {
      mask |= LANDLOCK_ACCESS_FS_REFER;
    }
    if abi >= 3 {
      mask |= LANDLOCK_ACCESS_FS_TRUNCATE;
    }
    mask
  }

  /// Builds and populates a close-on-exec Landlock ruleset file descriptor in
  /// the parent process before `fork`/`spawn`. All filesystem opens and
  /// allocations happen here, never inside `pre_exec`.
  pub(crate) fn build_landlock_ruleset(policy: &SandboxPolicy) -> Result<OwnedFd, String> {
    let abi = landlock_abi().ok_or_else(|| {
      "Linux Landlock sandboxing is unavailable on this kernel (disabled or unsupported)"
        .to_string()
    })?;
    if !policy.network && abi < 4 {
      return Err(format!(
        "sandbox.network: false requires Linux Landlock ABI v4+ (Linux 6.7+), kernel supports ABI v{abi}"
      ));
    }

    // Collect existing denied read paths; fail closed if a nonexistent
    // deny-read path lies inside a writable directory (where the child could
    // create it). Nonexistent deny-read paths outside all writable directories
    // cannot be created or read anyway.
    let mut denied: HashSet<PathBuf> = HashSet::new();
    for path in &policy.deny_read {
      if path.exists() || path.symlink_metadata().is_ok() {
        denied.insert(path.clone());
        if let Ok(canon) = std::fs::canonicalize(path) {
          denied.insert(canon);
        }
      } else if !policy.is_read_only() && policy.write.iter().any(|w| path.starts_with(w)) {
        return Err(format!(
          "Linux Landlock cannot enforce deny-read on nonexistent path {} inside writable directory",
          path.display()
        ));
      }
    }

    let handle_reads = !denied.is_empty();
    let write_rights = write_access_for_abi(abi);
    let handled_access_fs = if handle_reads {
      write_rights | READ_EXEC_ACCESS
    } else {
      write_rights
    };
    let handled_access_net = if !policy.network {
      LANDLOCK_ACCESS_NET_BIND_TCP | LANDLOCK_ACCESS_NET_CONNECT_TCP
    } else {
      0
    };
    let scoped = if !policy.network && abi >= 6 {
      LANDLOCK_SCOPE_ABSTRACT_UNIX_SOCKET
    } else {
      0
    };

    let attr = LandlockRulesetAttr {
      handled_access_fs,
      handled_access_net,
      scoped,
    };
    // Size matches the kernel ABI so older kernels never reject unknown fields.
    let attr_size = if abi >= 6 {
      std::mem::size_of::<LandlockRulesetAttr>()
    } else if abi >= 4 {
      std::mem::size_of::<u64>() * 2
    } else {
      std::mem::size_of::<u64>()
    };

    // SAFETY: `attr` is valid for `attr_size` bytes; returned fd is checked >= 0.
    let raw_fd =
      unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, &attr, attr_size, 0u32) };
    if raw_fd < 0 {
      return Err(format!(
        "landlock_create_ruleset failed: {}",
        std::io::Error::last_os_error()
      ));
    }
    // SAFETY: `raw_fd` is a newly created ruleset descriptor owned by us.
    let ruleset = unsafe { OwnedFd::from_raw_fd(raw_fd as RawFd) };
    // Mark FD_CLOEXEC so the ruleset fd is never leaked across execve or to
    // concurrent spawns.
    // SAFETY: `fcntl(F_SETFD, FD_CLOEXEC)` on our open ruleset descriptor.
    if unsafe { libc::fcntl(ruleset.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
      return Err(format!(
        "setting FD_CLOEXEC on Landlock ruleset failed: {}",
        std::io::Error::last_os_error()
      ));
    }

    // Standard devices always remain writable (including PTY slaves for Shell.Open).
    let dev_write = (LANDLOCK_ACCESS_FS_WRITE_FILE
      | if abi >= 3 {
        LANDLOCK_ACCESS_FS_TRUNCATE
      } else {
        0
      })
      & handled_access_fs;
    for dev in [
      "/dev/null",
      "/dev/zero",
      "/dev/full",
      "/dev/tty",
      "/dev/ptmx",
      "/dev/pts",
    ] {
      let path = Path::new(dev);
      if path.exists() {
        let _ = add_path_rule(ruleset.as_raw_fd(), path, dev_write, false);
      }
    }

    // Explicitly allowed write paths.
    if !policy.is_read_only() {
      for path in &policy.write {
        if !path.exists() {
          return Err(format!(
            "sandbox write path {} does not exist (Linux Landlock requires existing paths)",
            path.display()
          ));
        }
        add_path_rule(
          ruleset.as_raw_fd(),
          path,
          write_rights & handled_access_fs,
          false,
        )
        .map_err(|e| format!("sandbox write path {}: {e}", path.display()))?;
      }
    }

    // When `deny-read` is non-empty, allow reading/executing everywhere EXCEPT
    // the denied paths by walking top-down from `/` along the proper ancestors
    // of denied paths and granting read/exec on every non-denied sibling.
    if handle_reads && !denied.contains(Path::new("/")) {
      grant_read_complement(
        ruleset.as_raw_fd(),
        &denied,
        READ_EXEC_ACCESS & handled_access_fs,
      )?;
    }

    Ok(ruleset)
  }

  fn grant_read_complement(
    ruleset_fd: RawFd,
    denied: &HashSet<PathBuf>,
    read_rights: u64,
  ) -> Result<(), String> {
    let mut ancestors: HashSet<PathBuf> = HashSet::new();
    for path in denied {
      let mut cur = path.parent();
      while let Some(parent) = cur {
        ancestors.insert(parent.to_path_buf());
        cur = parent.parent();
      }
    }

    let mut queue: Vec<PathBuf> = ancestors.iter().cloned().collect();
    queue.sort();
    for dir in queue {
      let entries = std::fs::read_dir(&dir).map_err(|e| {
        format!(
          "Linux Landlock deny-read cannot inspect ancestor directory {}: {e}",
          dir.display()
        )
      })?;
      for entry in entries {
        let entry = match entry {
          Ok(e) => e,
          Err(_) => continue,
        };
        let path = entry.path();
        if denied.iter().any(|d| path == *d || path.starts_with(d)) {
          continue;
        }
        if ancestors.contains(&path) {
          continue;
        }
        // Symlinks resolve to targets whose canonical paths are already covered
        // by this top-down walk from `/`; skipping them avoids accidentally
        // following a symlink into a denied subtree.
        if let Ok(ft) = entry.file_type()
          && ft.is_symlink()
        {
          continue;
        }
        // Best-effort for transient entries in shared directories like `/tmp`.
        let _ = add_path_rule(ruleset_fd, &path, read_rights, true);
      }
    }
    Ok(())
  }

  fn add_path_rule(
    ruleset_fd: RawFd,
    path: &Path,
    rights: u64,
    no_follow: bool,
  ) -> std::io::Result<()> {
    let cpath = CString::new(path.as_os_str().as_bytes())
      .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "path contains NUL"))?;
    let mut flags = libc::O_PATH | libc::O_CLOEXEC;
    if no_follow {
      flags |= libc::O_NOFOLLOW;
    }
    // SAFETY: `cpath` is NUL-terminated; returned fd is checked >= 0.
    let raw_fd = unsafe { libc::open(cpath.as_ptr(), flags) };
    if raw_fd < 0 {
      return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `raw_fd` is a newly opened descriptor owned by us.
    let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };

    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `fstat` on our open `O_PATH` descriptor with valid output pointer.
    if unsafe { libc::fstat(fd.as_raw_fd(), stat.as_mut_ptr()) } < 0 {
      return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fstat` succeeded and initialized `stat`.
    let stat = unsafe { stat.assume_init() };
    let is_dir = (stat.st_mode & libc::S_IFMT) == libc::S_IFDIR;
    let allowed_access = if is_dir {
      rights
    } else {
      rights & FILE_ACCESS_MASK
    };
    if allowed_access == 0 {
      return Ok(());
    }
    let rule = LandlockPathBeneathAttr {
      allowed_access,
      parent_fd: fd.as_raw_fd(),
    };
    // SAFETY: `ruleset_fd` is a valid ruleset fd and `rule` is valid for the
    // duration of the syscall.
    let rc = unsafe {
      libc::syscall(
        libc::SYS_landlock_add_rule,
        ruleset_fd,
        LANDLOCK_RULE_PATH_BENEATH,
        &rule,
        0u32,
      )
    };
    if rc < 0 {
      return Err(std::io::Error::last_os_error());
    }
    Ok(())
  }

  /// Async-signal-safe confinement step for `Command::pre_exec`. Calls only
  /// `prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0)` and `landlock_restrict_self`.
  ///
  /// # Safety
  /// `ruleset_fd` must be a valid open Landlock ruleset descriptor inherited
  /// across `fork` (marked `FD_CLOEXEC` so it closes automatically on `exec`).
  pub(crate) unsafe fn apply_landlock_pre_exec(ruleset_fd: RawFd) -> std::io::Result<()> {
    // SAFETY: raw `prctl` syscall, async-signal-safe.
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } < 0 {
      return Err(std::io::Error::last_os_error());
    }
    // SAFETY: raw `landlock_restrict_self` syscall on a valid ruleset fd,
    // async-signal-safe.
    if unsafe { libc::syscall(libc::SYS_landlock_restrict_self, ruleset_fd, 0u32) } < 0 {
      return Err(std::io::Error::last_os_error());
    }
    Ok(())
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn seatbelt_profile_renders_write_ro_deny_read_and_no_network() {
    let policy = SandboxPolicy {
      write: vec![PathBuf::from("/private/tmp/work")],
      read_only: false,
      deny_read: vec![PathBuf::from("/Users/test/.ssh")],
      network: false,
    };
    let profile = seatbelt_profile(&policy).unwrap();
    assert!(profile.contains("(deny file-write*)"), "{profile}");
    assert!(
      profile.contains("(allow file-write* (subpath \"/private/tmp/work\"))"),
      "{profile}"
    );
    assert!(
      profile.contains("(deny file-read* (subpath \"/Users/test/.ssh\"))"),
      "{profile}"
    );
    assert!(profile.contains("(deny network*)"), "{profile}");

    let ro = SandboxPolicy::read_only();
    let ro_profile = seatbelt_profile(&ro).unwrap();
    assert!(ro_profile.contains("(deny file-write*)"), "{ro_profile}");
    assert!(
      !ro_profile.contains("(allow file-write* (subpath"),
      "{ro_profile}"
    );
    assert!(!ro_profile.contains("(deny network*)"), "{ro_profile}");
  }

  #[test]
  fn seatbelt_escapes_quotes_and_rejects_newlines() {
    let policy = SandboxPolicy {
      write: vec![PathBuf::from("/tmp/a\"b\\c")],
      read_only: false,
      deny_read: vec![],
      network: true,
    };
    let profile = seatbelt_profile(&policy).unwrap();
    assert!(
      profile.contains(r#"(allow file-write* (subpath "/tmp/a\"b\\c"))"#),
      "{profile}"
    );
    let bad = SandboxPolicy {
      write: vec![PathBuf::from("/tmp/bad\nline")],
      read_only: false,
      deny_read: vec![],
      network: true,
    };
    assert!(seatbelt_profile(&bad).is_err());
  }
}
