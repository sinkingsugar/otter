//! Hash maps with a fixed hasher, for the runtime's own tables.
//!
//! The standard maps seed SipHash randomly per process, so the probes a
//! lookup takes, and the instructions it executes, vary from run to run. The
//! instruction gate (docs/performance-gates.md) needs the same binary on the
//! same input to execute the same instructions, so the runtime's tables use
//! SipHash with fixed keys: the same function at the same cost, with one
//! layout. Their keys are names, types and storage from the program being
//! composed and run, which can already make the runtime do as much work as
//! it likes, so a fixed seed exposes nothing new. Maps a host passes in
//! (`defines`) stay standard.

use std::hash::{BuildHasherDefault, DefaultHasher, Hasher};

/// SipHash with fixed keys.
pub type FixedState = BuildHasherDefault<DefaultHasher>;
pub type HashMap<K, V> = std::collections::HashMap<K, V, FixedState>;
pub type HashSet<T> = std::collections::HashSet<T, FixedState>;

/// `DefaultHasher::new()` for a definition: its many small fields are put
/// together before they are hashed, since each write to SipHash costs as
/// much as hashing several of them.
pub(crate) struct Digest {
  hasher: DefaultHasher,
  buffer: [u8; 128],
  filled: usize,
}

impl Digest {
  pub(crate) fn new() -> Digest {
    Digest {
      hasher: DefaultHasher::new(),
      buffer: [0; 128],
      filled: 0,
    }
  }
}

impl Hasher for Digest {
  #[inline]
  fn write(&mut self, bytes: &[u8]) {
    if self.filled + bytes.len() > self.buffer.len() {
      self.hasher.write(&self.buffer[..self.filled]);
      self.filled = 0;
      if bytes.len() > self.buffer.len() {
        self.hasher.write(bytes);
        return;
      }
    }
    self.buffer[self.filled..][..bytes.len()].copy_from_slice(bytes);
    self.filled += bytes.len();
  }

  fn finish(&self) -> u64 {
    let mut hasher = self.hasher.clone();
    hasher.write(&self.buffer[..self.filled]);
    hasher.finish()
  }
}
