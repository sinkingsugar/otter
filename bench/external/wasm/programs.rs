//! The programs of the WebAssembly column (`references.sh` builds them).
//! Only those whose work LLVM cannot do away with: it turns the other
//! arithmetic and call programs into a formula or a loop, and a table or a
//! text of a script has no one counterpart in Rust.

use std::collections::HashMap;
use std::hint::black_box;

fn fibonacci(n: u32) -> u32 {
  if n <= 1 {
    return n;
  }
  fibonacci(n - 1) + fibonacci(n - 2)
}

#[unsafe(no_mangle)]
pub extern "C" fn b1_fibonacci() -> i64 {
  i64::from(fibonacci(black_box(30)))
}

#[unsafe(no_mangle)]
pub extern "C" fn b2_insert() -> i64 {
  let mut data: HashMap<String, i64> = HashMap::new();
  for x in 0..10_000 {
    data.insert(format!("key_{x}"), x * 2);
  }
  (0..10_000)
    .map(|x| data.get(&format!("key_{x}")).copied().unwrap_or(0))
    .sum()
}

#[unsafe(no_mangle)]
pub extern "C" fn b3_string_ops() -> i64 {
  let mut text = String::new();
  for x in 0..1000 {
    text.push_str(&format!("line_{x},"));
  }
  let mut made: Vec<String> = Vec::new();
  for part in text.split(',').filter(|part| !part.is_empty()) {
    made.push(part.to_uppercase().replace("LINE", "ITEM"));
  }
  black_box(&made).len() as i64
}

#[unsafe(no_mangle)]
pub extern "C" fn b7_pure_math() -> i64 {
  let mut total = 0;
  for x in 0..1_000_000 {
    // Without this LLVM works the sum out.
    let x: i64 = black_box(x);
    total += (((x + 1 + 2 + 3) * 2) - 1) + 5;
  }
  total
}
