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

/// A 32-bit hash of a short text, made for speed: two multiplications for up
/// to 16 bytes. Texts with one hash are easy to make up, so what uses it has
/// to bear them (`var::Index`).
#[inline]
pub(crate) fn short(text: &[u8]) -> u32 {
  const A: u64 = 0xa076_1d64_78bd_642f;
  const B: u64 = 0xe703_7ed1_a0b4_28db;
  /// Every bit of the product of the two.
  fn mix(x: u64, y: u64) -> u64 {
    let product = u128::from(x) * u128::from(y);
    product as u64 ^ (product >> 64) as u64
  }
  let word = |at: &[u8]| u64::from_le_bytes(*at.first_chunk().expect("eight bytes"));
  let half = |at: &[u8]| u64::from(u32::from_le_bytes(*at.first_chunk().expect("four bytes")));
  let mut hash = text.len() as u64 ^ B;
  let mut rest = text;
  while rest.len() > 16 {
    hash = mix(word(rest) ^ A, word(&rest[8..]) ^ hash);
    rest = &rest[16..];
  }
  let end = rest.len();
  // The first and the last bytes, which overlap in the middle.
  let (x, y) = match end {
    8.. => (word(rest), word(&rest[end - 8..])),
    4.. => (half(rest), half(&rest[end - 4..])),
    1.. => (
      u64::from(rest[0]),
      u64::from(rest[end / 2]) << 8 | u64::from(rest[end - 1]),
    ),
    0 => (0, 0),
  };
  (mix(mix(x ^ A, y ^ hash), B) >> 16) as u32
}
