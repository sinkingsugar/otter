//! Terminal output as plain text: escape sequences (CSI, OSC, DCS and the
//! other string controls, two-byte and nF escapes) removed, control
//! characters dropped, and carriage returns and backspaces applied as a
//! terminal would (a progress line `50%\r100%` reads `100%`). Pure Rust on
//! bytes, so it never panics on cut or invalid input: a sequence cut short
//! at the end of the input is dropped whole.

const ESC: u8 = 0x1b;
const BEL: u8 = 0x07;

/// The length of the escape sequence at the start of `b` (which starts with
/// ESC); the rest of the input when it is cut short.
pub fn escape_len(b: &[u8]) -> usize {
  debug_assert_eq!(b.first(), Some(&ESC));
  let Some(&kind) = b.get(1) else {
    return b.len();
  };
  match kind {
    // CSI: parameters and intermediates (0x20-0x3F), then a final byte.
    b'[' => {
      for (j, &c) in b.iter().enumerate().skip(2) {
        match c {
          0x40..=0x7e => return j + 1,
          0x20..=0x3f => {}
          // A control or a byte that cannot be in a CSI ends it here.
          _ => return j,
        }
      }
      b.len()
    }
    // OSC, DCS, SOS, PM, APC: strings ended by ST (ESC \) or BEL.
    b']' | b'P' | b'X' | b'^' | b'_' => {
      let mut j = 2;
      while j < b.len() {
        match b[j] {
          BEL => return j + 1,
          ESC if b.get(j + 1) == Some(&b'\\') => return j + 2,
          ESC => return j,
          _ => j += 1,
        }
      }
      b.len()
    }
    // nF: intermediates, then a final byte (`ESC ( B`).
    0x20..=0x2f => {
      let mut j = 1;
      while j < b.len() && (0x20..=0x2f).contains(&b[j]) {
        j += 1;
      }
      if j < b.len() && (0x30..=0x7e).contains(&b[j]) {
        j + 1
      } else {
        j
      }
    }
    // Two-byte escapes (`ESC 7`, `ESC =`, `ESC c`, ...).
    0x30..=0x7e => 2,
    // A lone ESC.
    _ => 1,
  }
}

/// Whether `c` is a control character text keeps (`\n`, `\t`) or that
/// [`tidy`] applies (`\r`, backspace).
fn kept_control(c: u8) -> bool {
  matches!(c, b'\n' | b'\t' | b'\r' | 0x08)
}

/// `bytes` without escape sequences and control characters other than
/// newline, tab, carriage return and backspace.
pub fn strip_escapes(bytes: &[u8]) -> Vec<u8> {
  let mut out = Vec::with_capacity(bytes.len());
  let mut i = 0;
  while i < bytes.len() {
    let c = bytes[i];
    if c == ESC {
      i += escape_len(&bytes[i..]);
      continue;
    }
    if c >= 0x20 && c != 0x7f || kept_control(c) {
      out.push(c);
    }
    i += 1;
  }
  out
}

/// Applies carriage returns and backspaces per line, as a terminal shows
/// them: `\r` returns to the line's start and later text overwrites, a
/// backspace moves back one character. `\r\n` is a plain line end.
pub fn tidy(text: &str) -> String {
  if !text.contains(['\r', '\u{8}']) {
    return text.to_string();
  }
  let mut out = String::with_capacity(text.len());
  for (n, line) in text.split('\n').enumerate() {
    if n > 0 {
      out.push('\n');
    }
    if !line.contains(['\r', '\u{8}']) {
      out.push_str(line);
      continue;
    }
    let mut cells: Vec<char> = Vec::with_capacity(line.len());
    let mut cursor = 0usize;
    for c in line.chars() {
      match c {
        '\r' => cursor = 0,
        '\u{8}' => cursor = cursor.saturating_sub(1),
        c => {
          if cursor < cells.len() {
            cells[cursor] = c;
          } else {
            cells.push(c);
          }
          cursor += 1;
        }
      }
    }
    out.extend(cells);
  }
  out
}

/// Terminal output as plain text: escapes stripped, invalid UTF-8 replaced,
/// carriage returns and backspaces applied.
pub fn plain_text(bytes: &[u8]) -> String {
  tidy(&String::from_utf8_lossy(&strip_escapes(bytes)))
}

/// `bytes` without every occurrence of `marker`, and, unless `raw`, without
/// escape sequences and control characters other than newline and tab
/// (carriage returns and backspaces dropped too). With each kept byte's
/// index in `bytes`, so a match in the text maps back to the input.
pub fn strip_mapped(bytes: &[u8], marker: &[u8], raw: bool) -> (Vec<u8>, Vec<usize>) {
  let mut out = Vec::with_capacity(bytes.len());
  let mut map = Vec::with_capacity(bytes.len());
  let mut i = 0;
  while i < bytes.len() {
    if !marker.is_empty() && bytes[i..].starts_with(marker) {
      i += marker.len();
      continue;
    }
    let c = bytes[i];
    if !raw {
      if c == ESC {
        i += escape_len(&bytes[i..]);
        continue;
      }
      if (c < 0x20 || c == 0x7f) && !matches!(c, b'\n' | b'\t') {
        i += 1;
        continue;
      }
    }
    out.push(c);
    map.push(i);
    i += 1;
  }
  (out, map)
}

/// `haystack` without every occurrence of `needle`.
pub fn remove_all(haystack: &[u8], needle: &[u8]) -> Vec<u8> {
  if needle.is_empty() || haystack.len() < needle.len() {
    return haystack.to_vec();
  }
  let mut out = Vec::with_capacity(haystack.len());
  let mut i = 0;
  while i < haystack.len() {
    if haystack[i..].starts_with(needle) {
      i += needle.len();
    } else {
      out.push(haystack[i]);
      i += 1;
    }
  }
  out
}

/// The index of the first occurrence of `needle` in `haystack`.
pub fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
  if needle.is_empty() || haystack.len() < needle.len() {
    return None;
  }
  haystack.windows(needle.len()).position(|w| w == needle)
}

/// The index of the last occurrence of `needle` in `haystack`.
pub fn rfind(haystack: &[u8], needle: &[u8]) -> Option<usize> {
  if needle.is_empty() || haystack.len() < needle.len() {
    return None;
  }
  haystack.windows(needle.len()).rposition(|w| w == needle)
}

/// The most bytes an unfinished escape sequence at the end of the output
/// is held back for: a string control (OSC, DCS) that never ends must not
/// keep everything after it from being read.
const MAX_HOLDBACK: usize = 4096;

/// Whether the escape sequence at the start of `b` (which starts with ESC)
/// is whole: `false` when `b` ends before the sequence does, so more bytes
/// may still complete it.
fn escape_complete(b: &[u8]) -> bool {
  let Some(&kind) = b.get(1) else {
    return false;
  };
  match kind {
    b'[' => b.iter().skip(2).any(|&c| !(0x20..=0x3f).contains(&c)),
    b']' | b'P' | b'X' | b'^' | b'_' => {
      let mut j = 2;
      while j < b.len() {
        match b[j] {
          BEL => return true,
          // ST, or an ESC that ends the string: decided by the next byte.
          ESC => return j + 1 < b.len(),
          _ => j += 1,
        }
      }
      false
    }
    0x20..=0x2f => b.iter().skip(1).any(|&c| !(0x20..=0x2f).contains(&c)),
    _ => true,
  }
}

/// How many bytes at the end of `b` make an incomplete UTF-8 character: a
/// leading byte and fewer continuation bytes than it announces.
fn incomplete_utf8(b: &[u8]) -> usize {
  for back in 1..=b.len().min(3) {
    let c = b[b.len() - back];
    if c & 0xc0 == 0x80 {
      continue;
    }
    let need = match c {
      0xc0..=0xdf => 2,
      0xe0..=0xef => 3,
      0xf0..=0xf7 => 4,
      _ => return 0,
    };
    return if back < need { back } else { 0 };
  }
  0
}

/// The length of the longest prefix of `b` that ends at a boundary: not
/// inside a UTF-8 character and, with `escapes`, not inside an escape
/// sequence that later bytes may complete. The rest is held back until more
/// output arrives (or the stream ends), so text cut between two reads is
/// never split into replacement characters or a leaked sequence. An
/// unfinished sequence that started more than [`MAX_HOLDBACK`] bytes from
/// the end is not held back: everything is complete.
pub fn complete_len(b: &[u8], escapes: bool) -> usize {
  if escapes {
    let mut i = 0;
    while i < b.len() {
      if b[i] == ESC {
        if !escape_complete(&b[i..]) {
          return if b.len() - i > MAX_HOLDBACK {
            b.len()
          } else {
            i
          };
        }
        i += escape_len(&b[i..]).max(1);
      } else {
        i += 1;
      }
    }
  }
  b.len() - incomplete_utf8(b)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn strips_every_kind_of_sequence() {
    let input = b"\x1b[1;31mred\x1b[0m \x1b]0;title\x07osc \x1b]8;;http://x\x1b\\link\x1b]8;;\x1b\\ \x1bPdcs\x1b\\\x1b(Bplain\x1b7\x1b=\x07";
    assert_eq!(plain_text(input), "red osc link plain");
  }

  #[test]
  fn cut_and_lone_sequences_do_not_panic() {
    for input in [
      &b"\x1b"[..],
      b"\x1b[",
      b"\x1b[31",
      b"\x1b]0;unterminated",
      b"a\x1b",
      b"\x1b(",
      b"\x1bP",
      b"\x1b[\x0a1",
    ] {
      let _ = plain_text(input);
      let _ = strip_mapped(input, b"M", false);
    }
    assert_eq!(plain_text(b"a\x1b[31"), "a");
    // A control inside a CSI ends it; the newline is kept.
    assert_eq!(plain_text(b"\x1b[3\nx"), "\nx");
  }

  #[test]
  fn carriage_returns_and_backspaces_overwrite() {
    assert_eq!(plain_text(b"50%\r100%\r\nnext\r\n"), "100%\nnext\n");
    assert_eq!(plain_text(b"abc\x08\x08X"), "aXc");
    assert_eq!(plain_text(b"long line\rshort"), "shortline");
    assert_eq!(plain_text(b"kept\r"), "kept");
    // Invalid UTF-8 is replaced, not dropped.
    assert_eq!(plain_text(b"a\xffb"), "a\u{fffd}b");
  }

  #[test]
  fn mapped_text_points_back_into_the_input() {
    let input = b"\x1b[32mok\x1b[0m MARKdone";
    let (text, map) = strip_mapped(input, b"MARK", false);
    assert_eq!(text, b"ok done");
    assert_eq!(input[map[0]], b'o');
    assert_eq!(map[map.len() - 1], input.len() - 1);
    let (raw, _) = strip_mapped(input, b"MARK", true);
    assert_eq!(raw, b"\x1b[32mok\x1b[0m done");
  }

  #[test]
  fn helpers() {
    assert_eq!(remove_all(b"xMyMz", b"M"), b"xyz");
    assert_eq!(remove_all(b"ab", b"abc"), b"ab");
    assert_eq!(find(b"", b"z"), None);
    assert_eq!(find(b"aXbXc", b"X"), Some(1));
    assert_eq!(find(b"abc", b"z"), None);
    assert_eq!(rfind(b"aXbXc", b"X"), Some(3));
    assert_eq!(rfind(b"abc", b"z"), None);
    assert_eq!(rfind(b"", b"z"), None);
  }

  #[test]
  fn incomplete_tails_are_held_back() {
    // UTF-8: "é" is c3 a9, "✓" is e2 9c 93, "😀" is f0 9f 98 80.
    assert_eq!(complete_len(b"ab\xc3", true), 2);
    assert_eq!(complete_len("abé".as_bytes(), true), 4);
    assert_eq!(complete_len(b"a\xe2\x9c", false), 1);
    assert_eq!(complete_len(b"a\xf0\x9f\x98", false), 1);
    assert_eq!(complete_len("a😀".as_bytes(), false), 5);
    // Invalid bytes are not held (they never complete).
    assert_eq!(complete_len(b"a\xff", true), 2);
    assert_eq!(complete_len(b"a\x80", true), 2);
    // Escapes: cut CSI, OSC without its terminator, a lone ESC, ESC of ST.
    assert_eq!(complete_len(b"ok\x1b", true), 2);
    assert_eq!(complete_len(b"ok\x1b[1;3", true), 2);
    assert_eq!(complete_len(b"ok\x1b[1;31m", true), 9);
    assert_eq!(complete_len(b"ok\x1b]0;title", true), 2);
    assert_eq!(complete_len(b"ok\x1b]0;title\x1b", true), 2);
    assert_eq!(complete_len(b"ok\x1b]0;title\x1b\\x", true), 14);
    assert_eq!(complete_len(b"ok\x1b(", true), 2);
    assert_eq!(complete_len(b"ok\x1b(B", true), 5);
    // Raw output keeps escapes as they are.
    assert_eq!(complete_len(b"ok\x1b[1;3", false), 7);
  }

  #[test]
  fn holdback_is_capped() {
    // An unterminated OSC within the cap is held back.
    let mut near = b"ok\x1b]0;".to_vec();
    near.extend(std::iter::repeat_n(b'x', MAX_HOLDBACK - 4));
    assert_eq!(near.len() - 2, MAX_HOLDBACK);
    assert_eq!(complete_len(&near, true), 2);
    // One that started further back than the cap is not.
    let mut far = b"ok\x1b]0;".to_vec();
    far.extend(std::iter::repeat_n(b'x', MAX_HOLDBACK));
    assert_eq!(complete_len(&far, true), far.len());
    let mut dcs = b"\x1bP".to_vec();
    dcs.extend(std::iter::repeat_n(b'y', 2 * MAX_HOLDBACK));
    assert_eq!(complete_len(&dcs, true), dcs.len());
  }
}
