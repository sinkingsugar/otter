//! Shared helpers for `process` and `session`: working-directory resolution,
//! timeout validation, and graceful shutdown tracking for child cleanup.

use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use otter_core::fs_access::FsAccess;

/// Resolves the child's working directory against `access`, always returning a
/// concrete existing directory path. Runs filesystem calls, so call off the
/// engine thread (on a blocking pool).
///
/// Note: `FsAccess` only governs which working directory is chosen; it does
/// not OS-sandbox what a spawned child process can read or write.
pub(crate) fn resolve_cwd(access: &FsAccess, cwd: Option<&str>) -> Result<PathBuf, String> {
  let path = match cwd {
    Some(dir) => {
      if dir.is_empty() || dir.contains('\0') {
        return Err("cwd must be a non-empty path without NUL bytes".to_string());
      }
      access
        .resolve(Path::new(dir), false)
        .map_err(|e| format!("cwd {dir:?}: {e}"))?
    }
    None => {
      let resolved = access
        .resolve(Path::new("."), false)
        .map_err(|e| format!("cwd: {e}"))?;
      if access.root().is_some() {
        resolved
      } else {
        std::env::current_dir().map_err(|e| format!("cwd: {e}"))?
      }
    }
  };
  let meta = std::fs::metadata(&path).map_err(|e| format!("cwd {}: {e}", path.display()))?;
  if !meta.is_dir() {
    return Err(format!("cwd {} is not a directory", path.display()));
  }
  Ok(path)
}

/// Upper bound on representable timeouts (10 years): fixed and independent of
/// host wall-clock time so compose remains strictly deterministic, while
/// guaranteeing `Instant::now().checked_add(d)` succeeds on every platform.
const MAX_TIMEOUT: Duration = Duration::from_secs(10 * 365 * 86_400);

/// Converts a finite second count into a `Duration`, rejecting NaN, infinity,
/// negative values, values above [`MAX_TIMEOUT`], and positive values so small
/// they round to zero when `allow_zero` is false. Deterministic: reads no clock.
pub(crate) fn duration_from_secs(
  secs: f64,
  allow_zero: bool,
  param: &str,
) -> Result<Duration, String> {
  if !secs.is_finite() {
    return Err(format!("{param} must be finite"));
  }
  if allow_zero {
    if secs < 0.0 {
      return Err(format!("{param} must not be negative"));
    }
    if secs == 0.0 {
      return Ok(Duration::ZERO);
    }
  } else if secs <= 0.0 {
    return Err(format!("{param} must be positive"));
  }
  let duration = Duration::try_from_secs_f64(secs)
    .map_err(|_| format!("{param} is too large to represent as a duration"))?;
  if !allow_zero && duration.is_zero() {
    return Err(format!("{param} is too small (rounded to zero)"));
  }
  if duration > MAX_TIMEOUT {
    return Err(format!("{param} is too large to represent as a deadline"));
  }
  Ok(duration)
}

/// Computes `Instant::now() + duration` without panicking on overflow.
#[cfg_attr(not(feature = "pty"), allow(dead_code))]
pub(crate) fn checked_deadline(duration: Duration, param: &str) -> Result<Instant, String> {
  Instant::now()
    .checked_add(duration)
    .ok_or_else(|| format!("{param} is too large to represent as a deadline"))
}

struct Tracker {
  active: Mutex<usize>,
  done: Condvar,
}

fn tracker() -> &'static Tracker {
  static TRACKER: OnceLock<Tracker> = OnceLock::new();
  TRACKER.get_or_init(|| Tracker {
    active: Mutex::new(0),
    done: Condvar::new(),
  })
}

/// Held while a spawned process or PTY teardown task is active so a host
/// exiting after cancellation (e.g. `otter run` on Ctrl-C) can wait for
/// in-flight child kills and reaps to finish.
pub(crate) struct CleanupGuard;

impl CleanupGuard {
  pub(crate) fn enter() -> CleanupGuard {
    let t = tracker();
    let mut n = t.active.lock().unwrap_or_else(|e| e.into_inner());
    *n += 1;
    CleanupGuard
  }
}

impl Drop for CleanupGuard {
  fn drop(&mut self) {
    let t = tracker();
    let mut n = t.active.lock().unwrap_or_else(|e| e.into_inner());
    *n = n.saturating_sub(1);
    if *n == 0 {
      t.done.notify_all();
    }
  }
}

/// Waits up to `timeout` for all in-flight child process and PTY session
/// cleanups to finish. Returns `true` if every active child/cleanup finished
/// before the deadline.
pub fn wait_for_cleanup(timeout: Duration) -> bool {
  let t = tracker();
  let mut n = t.active.lock().unwrap_or_else(|e| e.into_inner());
  let Some(deadline) = Instant::now().checked_add(timeout) else {
    while *n > 0 {
      n = t.done.wait(n).unwrap_or_else(|e| e.into_inner());
    }
    return true;
  };
  while *n > 0 {
    let now = Instant::now();
    if now >= deadline {
      return false;
    }
    let (guard, _) = t
      .done
      .wait_timeout(n, deadline - now)
      .unwrap_or_else(|e| e.into_inner());
    n = guard;
  }
  true
}
