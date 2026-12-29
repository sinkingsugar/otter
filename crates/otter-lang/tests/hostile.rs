//! Sources written to harm the host that compiles or runs them: each is
//! small, and each took gigabytes, minutes or the stack before it was
//! mended. A watchdog fails a regression that would hang. This is no bound on
//! compiling (docs/bounded-compiling.md), only the end of what grew without
//! one. Native only.

#![cfg(not(any(target_arch = "wasm32", target_os = "espidf")))]

use std::collections::HashMap;
use std::fmt::Write;
use std::sync::mpsc;
use std::time::Duration;

use otter_core::Catalog;
use otter_lang::{CallOptions, MemoryFiles, Source, Tool, ToolError, ToolInput};

fn tool(declarations: &str, body: &str, output: &str) -> String {
  format!(
    "{declarations}\n@fn(T input: {{input: {{}} env: {{}} working-dir: String}} output: {output} params: {{}} {{\n{body}\n}})\n{{definition: {{name: \"t\"}} use: \"T\"}}\n"
  )
}

/// Runs `f` on a thread with the usual stack; a minute is far too long.
fn bounded<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
  let (done, finished) = mpsc::channel();
  let worker = std::thread::spawn(move || {
    let _ = done.send(f());
  });
  match finished.recv_timeout(Duration::from_secs(60)) {
    Ok(out) => out,
    Err(mpsc::RecvTimeoutError::Disconnected) => {
      worker.join().unwrap();
      unreachable!("it sent nothing")
    }
    Err(mpsc::RecvTimeoutError::Timeout) => {
      eprintln!("not bounded");
      std::process::abort()
    }
  }
}

fn load(source: String) -> Result<Tool, ToolError> {
  bounded(move || {
    let catalog = Catalog::new(&[otter_core::shards::CATALOG]).unwrap();
    Tool::load_with(
      Source::new("t.otr", source),
      &catalog,
      &HashMap::new(),
      &MemoryFiles::default(),
    )
  })
}

fn refused(source: String) -> String {
  match load(source) {
    Err(e) => e.to_string(),
    Ok(_) => panic!("it compiles"),
  }
}

fn call(tool: Tool, fuel: u64) -> Result<String, String> {
  bounded(move || {
    let options = CallOptions {
      fuel: Some(fuel),
      value_bytes: Some(1024 * 1024),
      ..CallOptions::default()
    };
    match tool.call_with(&ToolInput::from_json("{}").unwrap(), &options) {
      Ok(out) => Ok(out.text),
      Err(e) => Err(e.to_string()),
    }
  })
}

/// `{a: r b: r}` of the table before: a type of 2^n parts in n lines.
fn doubled(leaf: &str, name: &str) -> String {
  let mut s = format!("{leaf} = {name}0\n");
  for i in 1..=45 {
    writeln!(s, "{{a: {name}{0} b: {name}{0}}} = {name}{i}", i - 1).unwrap();
  }
  s
}

#[test]
fn a_type_that_doubles_is_refused() {
  let (r, q) = (doubled("1", "r"), doubled("2.0", "q"));
  let any = doubled("1 | ToAny", "a");
  for body in [
    format!("{r}r45 | Take(\"zz\")"),
    format!("{r}{q}r45 | Is(q45) | ToAny"),
    format!("{any}{r}a45 | Var(v)\nr45 | Update(v)\n1 | ToAny"),
  ] {
    let e = refused(tool("", &body, "Any"));
    assert!(e.contains("[type-too-large]") && e.len() < 10_000, "{e}");
  }
}

/// Each function calls the one before twice: compiled once each, and what
/// one depends on is listed once.
#[test]
fn a_tree_of_calls_compiles_in_the_size_of_its_source() {
  for body in ["", "Repeat({ Pass } times: 1) "] {
    let mut chain = format!(
      "@fn(C0 input: Int output: Int params: {{}} {{ {body}Add(1) }})\n@fn(D0 input: Int output: Int params: {{}} {{ {body}Add(2) }})\n"
    );
    for i in 1..44 {
      for name in ["C", "D"] {
        let l = i - 1;
        writeln!(
          chain,
          "@fn({name}{i} input: Int output: Int params: {{}} {{ {body}C{l} | D{l} | C{l} }})"
        )
        .unwrap();
      }
    }
    let tool = load(tool(&chain, "0 | C43 | ToAny", "Any")).unwrap();
    // It runs as long as its fuel lasts, which pays for the frames each
    // call site keeps.
    assert!(call(tool, 10_000_000).unwrap_err().contains("out of fuel"));
  }
  // Looking for the shard at fault does not walk the tree path by path.
  let mut chain =
    "@fn(C0 input: Int output: Int params: {} { Repeat({ Pass } times: 1) })\n".to_string();
  for i in 1..40 {
    let l = i - 1;
    chain += &format!("@fn(C{i} input: Int output: Int params: {{}} {{ C{l} | C{l} }})\n");
  }
  let pure =
    format!("{chain}@fn(P input: Int output: Int pure: true params: {{}} {{ C39 | Log }})");
  let e = refused(tool(&pure, "0 | P | ToAny", "Any"));
  assert!(e.contains("Log has the effect `io`"), "{e}");
  let e = refused(tool(&chain, "#( 0 | C39 | Log ) | ToAny", "Any"));
  assert!(e.contains("`#( )` cannot run Log"), "{e}");
}

/// `input: Any` composes per input type: two new types per function doubled
/// the bodies per function.
#[test]
fn a_function_composes_for_so_many_input_types_and_no_more() {
  let mut chain = "@fn(M0 input: Any output: Int params: {} { 1 })\n".to_string();
  for i in 1..40 {
    let l = i - 1;
    writeln!(
      chain,
      "@fn(M{i} input: Any output: Int params: {{}} {{ [input] | M{l} {{a: input}} | M{l} }})"
    )
    .unwrap();
  }
  let e = refused(tool(&chain, "0 | M39 | ToAny", "Any"));
  assert!(e.contains("[too-many-input-types]"), "{e}");
}

/// The top-level code runs while the tool loads, before a host can give a
/// call its limits.
#[test]
fn the_definition_is_built_under_limits() {
  let t = tool("", "1 | ToAny", "Any");
  let with = |code: &str| refused(t.replace("{definition", &format!("{code}\n{{definition")));
  assert!(with("Repeat({} forever: true)").contains("out of fuel"));
  assert!(
    with("\"aaaaaaaa\" | Var(s) Repeat({ f\"{s}{s}\" | Update(s) } times: 40)")
      .contains("value limit")
  );
  // A shard that does not count what it makes may be used: then its work is
  // limited, not its values.
  assert!(with("[1] | Var(r) Remove(r {Is(1)}) Repeat({} forever: true)").contains("out of fuel"));
  assert!(load(t.replace("{definition", "[1] | Var(r) Remove(r {Is(1)})\n{definition")).is_ok());
}

#[test]
fn what_is_wrong_is_said_briefly() {
  // Strings in strings nest without a bracket of their own.
  let nested = format!("{}1{}", "f\"{".repeat(9000), "}\"".repeat(9000));
  let e = refused(tool("", &nested, "Any"));
  assert!(e.contains("[too-deep]"), "{:.300}", e);
  // One long line, wrong everywhere, is not printed whole for each.
  let e = refused(tool("", &"Xx ".repeat(5000), "Any"));
  assert!(e.len() < 5_000_000, "{} bytes", e.len());
  assert!(e.lines().nth(2).unwrap().ends_with('^'), "{:.900}", e);
}

/// `IndexOf` a run compares each element with each of the run's.
#[test]
fn looking_for_a_run_is_paid_for() {
  let source = tool(
    "",
    "[1] | Var(q) Repeat({ q | Extend(q) } times: 15)\n[1] | Var(r) Repeat({ r | Extend(r) } times: 14)\n2 | Push(r)\nq | IndexOf(r) | ToAny",
    "Any",
  );
  assert!(
    call(load(source).unwrap(), 50_000_000)
      .unwrap_err()
      .contains("out of fuel")
  );
  let found = |all: &str| {
    let source = tool(
      "",
      &format!("[0 1 1 0 1 1] = q\n[1 1] = r\nq | IndexOf(r{all}) | ToAny"),
      "Any",
    );
    call(load(source).unwrap(), 100_000).unwrap()
  };
  assert_eq!(found(""), "1");
  assert_eq!(found(" all: true"), "[1,4]");
}

/// A call site keeps its callee's frame: a tree of sites keeps one for each,
/// and tests them all each time its root is called, even to run none.
#[test]
fn kept_frames_are_paid_for() {
  let mut big = "@fn(L0 input: Int output: Int params: {} {\n".to_string();
  for i in 0..500 {
    writeln!(big, "{i} = v{i}").unwrap();
  }
  big += "v1 })\n";
  for i in 1..5 {
    let calls = format!("0 | L{}\n", i - 1).repeat(20);
    writeln!(
      big,
      "@fn(L{i} input: Int output: Int params: {{}} {{ {calls} }})"
    )
    .unwrap();
  }
  // 160,000 frames of 12 KB.
  let tool_ = load(tool(&big, "0 | L4 | ToAny", "Any")).unwrap();
  assert!(call(tool_, 5_000_000).unwrap_err().contains("out of fuel"));

  let body = (0..30).map(|i| format!("Add({i}) ")).collect::<String>();
  let mut ready = format!("@fn(P0 input: Int output: Int params: {{}} {{ {body} }})\n");
  for i in 1..13 {
    let l = i - 1;
    writeln!(
      ready,
      "@fn(P{i} input: Int output: Int params: {{}} {{ {body} P{l} | P{l} }})"
    )
    .unwrap();
  }
  ready += "@fn(Root input: Int output: Int params: {} { If({IsMore(0)} { P12 } { 0 }) })";
  let calls = "1 | Var(k)\nRepeat({ k | Root 0 | Update(k) } forever: true)\n1 | ToAny";
  let tool_ = load(tool(&ready, calls, "Any")).unwrap();
  assert!(call(tool_, 12_000_000).unwrap_err().contains("out of fuel"));
}
