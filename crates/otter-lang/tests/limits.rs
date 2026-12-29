//! Limits of a run (docs/run-limits.md): with a fuel limit and a value limit
//! what a program makes is bounded, whatever it does; one that stays within
//! them gives what it gives without; and nothing in it can catch a limit.
//! Driven through `Mesh::tick_budgeted`, as a host does. A file of its own:
//! an allocator counts what each thread holds.
//!
//! `LIMIT_SEEDS=0..100000 cargo test --release -p otter-lang --test limits`
//! runs more generated programs.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;

use otter_core::compose::CompiledWire;
use otter_core::{Budget, Catalog, Mesh, Outcome, RunBudget, ShardDef, Type, Var, WireDef, shards};
use otter_lang::{MemoryFiles, Program, Source};

#[path = "common/programs.rs"]
mod programs;

struct Counting;
thread_local! {
  /// Bytes requested and not given back by this thread, and the most so far.
  static HELD: Cell<(isize, isize)> = const { Cell::new((0, 0)) };
}

fn count(bytes: isize) {
  let _ = HELD.try_with(|held| {
    let (now, most) = held.get();
    held.set((now + bytes, most.max(now + bytes)));
  });
}

// SAFETY: the system's allocator, counted.
unsafe impl GlobalAlloc for Counting {
  unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
    count(layout.size() as isize);
    unsafe { System.alloc(layout) }
  }
  unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
    count(-(layout.size() as isize));
    unsafe { System.dealloc(p, layout) }
  }
  unsafe fn realloc(&self, p: *mut u8, layout: Layout, size: usize) -> *mut u8 {
    // The old and the new may be there together.
    count(size as isize);
    let new = unsafe { System.realloc(p, layout, size) };
    count(-(layout.size() as isize));
    new
  }
}

#[global_allocator]
static ALLOC: Counting = Counting;

/// Runs `f`; the most this thread held meanwhile above what it did before.
fn peak<T>(f: impl FnOnce() -> T) -> (T, usize) {
  let before = HELD.with(|held| {
    let (now, _) = held.get();
    held.set((now, now));
    now
  });
  let result = f();
  let (_, most) = HELD.with(Cell::get);
  (result, (most - before) as usize)
}

/// What a run may hold, as docs/run-limits.md §3 says: so many bytes for each
/// unit of fuel spent, twice the value limit for what is printed to compare
/// or to say what is wrong (tested with 64 KiB), and a little whatever it does.
const PER_UNIT: usize = 4;
const ANYWAY: usize = (64 << 10) + 2 * (64 << 10);

fn load(text: &str) -> Program {
  let catalog = Catalog::new(&[shards::CATALOG, &[&host::CATCHES]]).expect("the core catalog");
  let source = Source::new("t.otr", text);
  Program::load_with(
    source,
    &catalog,
    &Default::default(),
    &MemoryFiles::default(),
  )
  .unwrap_or_else(|(_, d)| panic!("{d:?}\n{text}"))
}

/// A mesh with the program's functions, the mesh variable `m`, and `Main`
/// compiled as a wire.
fn compiled(program: &Program, depth: usize) -> Result<(Mesh, Arc<CompiledWire>), String> {
  let mut mesh = Mesh::new();
  mesh.declare_var("m", Var::Int(0), true);
  mesh.set_max_call_depth(depth);
  for f in &program.lowered.functions {
    mesh.add_function(f.clone());
  }
  mesh.add_wire(WireDef {
    name: "main".into(),
    looped: false,
    flow: vec![ShardDef::call("Main", vec![])],
  });
  let wire = mesh
    .compile("main", Type::none())
    .map_err(|e| format!("{e:?}"))?;
  Ok((mesh, wire))
}

fn fuel(units: u64) -> RunBudget {
  let budget = Budget {
    fuel: Some(units),
    ..Default::default()
  };
  budget.start()
}

/// Runs the wire to its end, whatever that is; `None` if it waits too long.
fn run_a_while(mesh: &mut Mesh, wire: &Arc<CompiledWire>, budget: &RunBudget) -> Option<Outcome> {
  let id = mesh.spawn(wire, Var::None).expect("spawns");
  for _ in 0..3 {
    if mesh.tick_budgeted(budget) == 0 {
      break;
    }
  }
  if mesh.outcome(id).is_none() {
    mesh.cancel_all();
    mesh.take_finished();
    return None;
  }
  mesh.take_outcome(id)
}

fn run(mesh: &mut Mesh, wire: &Arc<CompiledWire>, budget: &RunBudget) -> Outcome {
  run_a_while(mesh, wire, budget).expect("finished")
}

/// The code of the limit an outcome names, if one ended the run.
fn limit(outcome: &Outcome) -> Option<&'static str> {
  match outcome {
    Outcome::Failed(err) => {
      let code = err.diagnostic()?.code;
      matches!(code, "out-of-fuel" | "value-limit" | "uncounted-shard").then_some(code)
    }
    _ => None,
  }
}

/// Programs that ask for gigabytes, or for work without end, in a few
/// hundred instructions.
fn greedy() -> Vec<(&'static str, String)> {
  let tree = "none | ToAny | Var(v) Repeat({ [v v] | ToAny | Update(v) } times: 50)";
  let tables = "none | ToAny | Var(v) Repeat({ {a: v b: v} | ToAny | Update(v) } times: 50)";
  let open = "{} | Var(t) none | ToAny | Var(v) Repeat({ {} | Var(u) v | Update(u \"k\") v | Update(u \"l\") u | ToAny | Update(v) } times: 50)";
  let long = "\"a\" | String.PadEnd(width: 60000) = k";
  let list = |of: &str| format!("[] | Var(s) Repeat({{ {of} | Push(s) }} forever: true)");
  let programs = [
    ("a text doubled", "\"aaaaaaaa\" | Var(s) Repeat({ [s s] | String.Format | Update(s) } times: 50)".into()),
    ("a text doubled as an f-string", "\"aaaaaaaa\" | Var(s) Repeat({ f\"{s}{s}\" | Update(s) } times: 50)".into()),
    ("a text appended to itself", "\"aaaaaaaa\" | Var(s) Repeat({ s | AppendTo(s) } times: 50)".into()),
    ("a text put before itself", "\"aaaaaaaa\" | Var(s) Repeat({ s | PrependTo(s) } times: 50)".into()),
    ("texts kept", "\"\" | Var(t) [] | Var(s) Repeat({ \"b\" | AppendTo(t) t | Push(s) } forever: true)".into()),
    ("a text padded", "\"a\" | String.PadEnd(width: 1000000000)".into()),
    ("bytes as hex, again", "\"aaaaaaaa\" | Var(s) Repeat({ s | ToHex | Update(s) } times: 50)".into()),
    ("a list pushed to", list("1")),
    ("small lists kept", list("[1]")),
    ("lists grown by one and kept", "[] | Var(all) Repeat({ [] | Var(s) 1 | Push(s) s | Push(all) } forever: true)".into()),
    ("a list extended by itself", "[1 2] | Var(s) Repeat({ s | Extend(s) } times: 50)".into()),
    ("a list pushed to while shared", "[1 2] | Var(s) Repeat({ s = held 1 | Push(s) held | Count } forever: true)".into()),
    ("a list read from the front", "[0] | Var(s) Repeat({ 1 | Push(s) } times: 1500) Repeat({ 1 | Push(s) PopFront(s) } forever: true)".into()),
    ("records kept", list("{a: 1 b: 2.0 c: \"x\"}")),
    ("records that hold the last", "none | ToAny | Var(v) Repeat({ {a: v b: 1} | ToAny | Update(v) } times: 100)".into()),
    ("a table grown", "{} | Var(t) 0 | Var(i) Repeat({ i | ToString = k i | Update(t k) Math.Inc(i) } forever: true)".into()),
    ("a table changed while shared", "{} | Var(t) 0 | Var(i) Repeat({ i | ToString = k i | Update(t k) Math.Inc(i) } times: 900) Repeat({ t = held 1 | Update(t \"5\") held | Count } forever: true)".into()),
    ("lists of lists printed", format!("{tree} v | ToString")),
    ("lists of lists in a text", format!("{tree} f\"{{v}}\"")),
    ("lists of lists compared", format!("{tree} v | Is(v)")),
    ("lists of lists asserted", format!("{tree} v | Assert.Is(v)")),
    ("lists of lists looked for", format!("{tree} [v] = in v | IsAny(in)")),
    ("lists of lists matched", format!("{tree} v | Match([1 {{1}}] default: {{2}})")),
    ("tables of tables printed", format!("{tables} v | ToString")),
    ("open tables of tables printed", format!("{open} v | ToString")),
    ("a run looked for", "[] | Var(s) [] | Var(r) Repeat({ 1 | Push(s) } times: 1500) Repeat({ 1 | Push(r) } times: 700) 2 | Push(r) Repeat({ s | IndexOf(r) } forever: true)".into()),
    ("a long key looked up", format!("{long} {{}} | Var(t) 1 | Update(t k) Repeat({{ t | Take(k) }} forever: true)")),
    ("a long key that is not there", format!("{long} {{a: 1}} | ToAnyTable | Var(t) Repeat({{ t | Take(k) }} forever: true)")),
    ("a long key set", format!("{long} {{}} | Var(t) Repeat({{ 1 | Update(t k) }} forever: true)")),
    ("a long key asked for with a default", format!("{long} {{}} | Var(t) Repeat({{ Get(t k default: 1) }} forever: true)")),
    ("long keys gone through", format!("{long} {{}} | Var(t) 1 | Update(t k) f\"{{k}}b\" = l 2 | Update(t l) Repeat({{ t | Map({{ToAny}}) }} forever: true)")),
    ("a type asked of a long list", "[] | Var(s) Repeat({ 1 | Push(s) } times: 1500) s | ToAny | Var(any) Repeat({ Get(any default: 1) } forever: true)".into()),
    ("a long text counted", format!("{long} Repeat({{ k | Count }} forever: true)")),
    ("a long text read as a number", format!("{long} Repeat({{ k | StringToBytes }} forever: true)")),
  ];
  let mut programs: Vec<(&'static str, String)> = programs.into();
  for (name, body) in [
    (
      "texts joined",
      r#""aaaaaaaa" | Var(s) Repeat({ [s s] | String.Join | Update(s) } times: 50)"#,
    ),
    (
      "texts joined with themselves",
      r#""aaaaaaaa" | Var(s) Repeat({ [s s] = two two | String.Join(s) | Update(s) } times: 50)"#,
    ),
    (
      "a list joined",
      r#""aaaaaaaa" | Var(s) [] | Var(all) Repeat({ s | Push(all) all | String.Join | Update(s) } times: 50)"#,
    ),
    (
      "a text put into itself",
      r#""aaaaaaaa" | Var(s) Repeat({ s | String.Replace("a" s) | Update(s) } times: 50)"#,
    ),
    (
      "a text split",
      r#""a" | String.PadEnd(width: 1000 with: "a") = s [] | Var(all) Repeat({ s | String.Split("a") | Push(all) } forever: true)"#,
    ),
    (
      "a text split at itself",
      r#""a" | String.PadEnd(width: 1000 with: "a") = s [] | Var(all) Repeat({ s | String.Split("aa" keep-separator: true) | Push(all) } forever: true)"#,
    ),
    (
      "a text of escapes",
      r#"" " | String.PadEnd(width: 9000) = s [] | Var(all) Repeat({ s | String.EncodeURI | Push(all) } forever: true)"#,
    ),
    (
      "base64 of base64",
      r#""  " | Var(s) Repeat({ s | ToBase64 | Update(s) } times: 90)"#,
    ),
    (
      "letters that grow in upper case",
      r#""ΐ" | String.PadEnd(width: 9000 with: "ΐ") = s [] | Var(all) Repeat({ s | String.ToUpper | Push(all) } forever: true)"#,
    ),
    (
      "parts of a list kept",
      r#"[] | Var(s) Repeat({ 1 | Push(s) } times: 1500) [] | Var(all) Repeat({ s | Slice(from: 1) | Push(all) } forever: true)"#,
    ),
    (
      "a list sorted again",
      r#"[] | Var(s) "a" | String.PadEnd(width: 600) = t Repeat({ [t "b"] | Push(s) } times: 90) [] | Var(all) Repeat({ s | Sort | Push(all) } forever: true)"#,
    ),
    (
      "json of json",
      r#""\"" | Var(s) Repeat({ s | ToJson | Update(s) } times: 50)"#,
    ),
    (
      "json with much space",
      r#"1 | ToAny | Var(v) Repeat({ [v] | ToAny | Update(v) } times: 50) [] | Var(all) Repeat({ v | Push(all) } times: 50) all | ToJson(indent: 16)"#,
    ),
    (
      "json lists read",
      r#""[[]" | Var(s) Repeat({ ",[]" | AppendTo(s) } times: 1000) "]" | AppendTo(s) [] | Var(all) Repeat({ s | FromJson | Push(all) } forever: true)"#,
    ),
    (
      "json tables read",
      r#""{" | Var(s) 9999 | Var(i) Repeat({ ["\"" i "\":0,"] | String.Format | AppendTo(s) i | Math.Subtract(1) | Update(i) } times: 400) "\"0\":0}" | AppendTo(s) [] | Var(all) Repeat({ s | FromJson | Push(all) } forever: true)"#,
    ),
    (
      "a json text too large as a value",
      r#""[[]" | Var(s) Repeat({ ",[]" | AppendTo(s) } times: 4000) "]" | AppendTo(s) s | FromJson"#,
    ),
    (
      "a failure that quotes a text",
      r#""01" | HexToBytes | BytesToString = c "" | String.PadEnd(width: 60000 with: c) | ToInt"#,
    ),
    (
      "a failure that is a text",
      r#""a" | String.PadEnd(width: 60000) | Fail"#,
    ),
    (
      "a failure that shows two values",
      r#"1 | ToAny | Var(v) Repeat({ [v v] | ToAny | Update(v) } times: 10) [v 1] | Assert.Is([v 2])"#,
    ),
    (
      "failures caught",
      r#"0 | Var(i) Repeat({ i | ToString = q {} | Var(t) i | Update(t q) Math.Inc(i) Maybe({ t | ToAny | ExpectInt } {0} silent: true) } forever: true)"#,
    ),
    (
      "long failures caught",
      r#""a" | String.PadEnd(width: 60000) = k Repeat({ Maybe({ k | Fail } silent: true) } forever: true)"#,
    ),
    (
      "messages of failures kept",
      r#""a" | String.PadEnd(width: 2000) = k [] | Var(all) Repeat({ Maybe({ k | Fail } {Push(all)} error: true silent: true) } forever: true)"#,
    ),
    (
      "failures that quote, kept",
      r#""a" | String.PadEnd(width: 60000) = k [] | Var(all) Repeat({ Maybe({ k | ToInt } {Push(all) 0} error: true silent: true) } forever: true)"#,
    ),
    (
      "a text doubled, caught",
      r#""aaaaaaaa" | Var(s) Maybe({ Repeat({ [s s] | String.Join | Update(s) } times: 50) } silent: true)"#,
    ),
    (
      "a text doubled, each time caught",
      r#""aaaaaaaa" | Var(s) Repeat({ Maybe({ [s s] | String.Join | Update(s) } {"b"} error: true silent: true) } times: 50)"#,
    ),
    // Shards nobody looked at yet, or that cannot be counted: refused, not
    // run.
    ("Log", r#""x" | Log"#),
    ("Maybe", "Maybe({1})"),
    ("Remove", "[1 2] | Var(s) Remove(s {Is(1)})"),
    ("Date.Parse", r#""2026-12-29" | Date.Parse"#),
  ] {
    programs.push((name, body.into()));
  }
  programs.push(("lists of lists as json", format!("{tree} v | ToJson")));
  programs.push((
    "lists of lists as spaced json",
    format!("{tree} v | ToJson(indent: 4)"),
  ));
  programs
}

fn main_of(body: &str) -> String {
  format!("@fn(Main input: None output: Any params: {{}} {{ {body}  none | ToAny }})")
}

/// Each greedy program ends at a limit, soon, having held what the fuel it
/// spent allows; also inside calls, on the flat stack and on frames.
#[test]
#[cfg_attr(miri, ignore = "millions of instructions")]
fn greedy_programs_end_within_their_bound() {
  let (units, bytes) = (1_000_000, 64 << 10);
  let types = Type::registered();
  let mut worst = (0.0, "");
  for (name, body) in greedy() {
    let refused = matches!(name, "Log" | "Maybe" | "Remove" | "Date.Parse");
    let called = format!(
      "@fn(Work input: Int output: Any params: {{}} {{ = n  n | If({{IsMore(0)}} {{ n | Math.Subtract(1) | Work }} {{ {body}  none | ToAny }}) }})
@fn(Main input: None output: Any params: {{}} {{ 3 | Work }})"
    );
    for text in [main_of(&body), called] {
      for flat in [true, false] {
        let program = load(&text);
        let (mut mesh, wire) = compiled(&program, 64).unwrap_or_else(|e| panic!("{name}: {e}"));
        mesh.set_flat_calls(flat);
        let budget = fuel(units).limit_values(bytes);
        let started = std::time::Instant::now();
        let (outcome, held) = peak(|| run(&mut mesh, &wire, &budget));
        let code = limit(&outcome);
        // Two fail by themselves, and what they say is held too.
        let fails = name.starts_with("a failure");
        assert_eq!(
          (code.is_some(), code == Some("uncounted-shard")),
          (!fails, refused),
          "{name}, flat {flat}: {:.300}",
          format!("{outcome:?}")
        );
        if refused {
          assert_eq!(budget.fuel_used(), 0, "{name} ran");
        }
        let spent = budget.fuel_used().min(units) as usize;
        assert!(
          held <= PER_UNIT * spent + ANYWAY,
          "{name}, flat {flat}: held {held} bytes for {spent} units"
        );
        let each = held.saturating_sub(ANYWAY) as f64 / spent.max(1) as f64;
        if each > worst.0 {
          worst = (each, name);
        }
        let slow = std::time::Duration::from_secs(if cfg!(debug_assertions) { 20 } else { 2 });
        assert!(started.elapsed() < slow, "{name}: {:?}", started.elapsed());
      }
    }
  }
  // Failures that name the type of what they got, thousands of them caught,
  // each of another table: none is kept.
  assert!(Type::registered() < types + 1000, "types were made");
  println!("the most for a unit: {:.2} bytes, {}", worst.0, worst.1);
}

/// What an operation costs under a value limit goes by the size of what it
/// reads, copies or makes: on something a hundred times as large it costs so
/// much more for each element or byte, on the flat stack and on frames. The
/// bound on memory does not show it for work that leaves nothing behind.
#[test]
fn an_operation_is_paid_for_by_its_size() {
  let list = "[] | Var(s) Repeat({ 1 | Push(s) } times: SIZE)";
  let table =
    "{} | Var(t) 0 | Var(i) Repeat({ i | ToString = q i | Update(t q) Math.Inc(i) } times: SIZE)";
  let text = "\"a\" | String.PadEnd(width: SIZE) = k {} | Var(t) 1 | Update(t k)";
  // What is done, on what, and the least it costs for each.
  let cases = [
    (
      "a list copied to be pushed to",
      list,
      "s = held 1 | Push(s) held | Count",
      32.0,
    ),
    (
      "a list copied to be changed",
      list,
      "s = held PopFront(s) 1 | Push(s) held | Count",
      32.0,
    ),
    (
      "a table copied to be set",
      table,
      "t = held 1 | Update(t \"5\") held | Count",
      48.0,
    ),
    (
      "a list made",
      "1 | Var(n)",
      "[ITEMS] = made made | Count",
      32.0,
    ),
    ("a list sorted", list, "s | Sort", 40.0),
    ("a list reversed", list, "s | Reverse", 32.0),
    ("a list compared", list, "s = other s | Is(other)", 2.0),
    ("a list narrowed", list, "s | ToAny | ExpectIntSeq", 1.0),
    ("a list asked for its type", list, "s | ToAny | IsSeq", 1.0),
    (
      "a list asked for with a default",
      &format!("{list} s | ToAny | Var(any)"),
      "Get(any default: 1)",
      1.0,
    ),
    (
      "a list as an element",
      list,
      "[s] = holds holds | Count",
      1.0,
    ),
    ("a table gone through", table, "t | Map({ToAny})", 48.0),
    ("a text looked up", text, "t | Take(k)", 1.0 / 16.0),
    (
      "a text looked up and used",
      text,
      "t | Take(k) | ExpectInt",
      1.0 / 16.0,
    ),
    (
      "a text looked up and compared",
      text,
      "t | Take(k) | Assert.Is(1)",
      1.0 / 16.0,
    ),
    (
      "a text looked up with a default",
      text,
      "Get(t k default: 2)",
      1.0 / 16.0,
    ),
    ("a text set as a key", text, "1 | Update(t k)", 1.0 / 16.0),
    (
      "a table with long keys gone through",
      text,
      "t | Map({ToAny})",
      1.0 / 16.0,
    ),
    ("a text counted", text, "k | Count", 1.0 / 16.0),
    (
      "a text looked into",
      text,
      "k | String.Contains(\"b\")",
      1.0 / 16.0,
    ),
    ("a text split", text, "k | String.Split(\"b\")", 1.0),
    (
      "a text replaced in",
      text,
      "k | String.Replace(\"b\" \"cc\")",
      1.0,
    ),
    (
      "a failure that is a text",
      text,
      "Maybe({k | Fail} silent: true)",
      1.0,
    ),
    (
      "a failure's text used",
      text,
      "Maybe({k | Fail} {Pass} error: true silent: true)",
      2.0,
    ),
    ("a text as json", text, "k | ToJson", 1.0),
    ("json read", text, "[k] | ToJson | FromJson", 2.0),
    (
      "a call that lets go of its slots",
      "",
      "0 | Wide",
      1.0 / 16.0,
    ),
  ];
  let spent = |setup: &str, op: &str, size: usize, times: usize, flat: bool| {
    let slots: String = (0..size).map(|i| format!("t | Var(v{i}) ")).collect();
    let text = format!(
      "@fn(Wide input: Int output: Int params: {{}} {{ = n  n | When({{IsMore(1000000)}} {{ n | ToString = t {slots} }})  n | If({{IsLessEqual(0)}} {{0}} {{ n | Math.Subtract(1) | Wide }}) }})
@fn(Main input: None output: Any params: {{}} {{ {setup} Repeat({{ {op} }} times: {times}) none | ToAny }})"
    );
    let text = text
      .replace("SIZE", &size.to_string())
      .replace("ITEMS", &"n ".repeat(size));
    let (mut mesh, wire) = compiled(&load(&text), 64).unwrap_or_else(|e| panic!("{op}: {e}"));
    mesh.set_flat_calls(flat);
    let budget = fuel(1 << 40).limit_values(1 << 30);
    let outcome = run(&mut mesh, &wire, &budget);
    assert!(
      matches!(outcome, Outcome::Completed(_)),
      "{op}: {outcome:?}"
    );
    let in_full = fuel(1 << 40).limit_values(1 << 30).count_in_full();
    run(&mut mesh, &wire, &in_full);
    assert_eq!(budget.fuel_used(), in_full.fuel_used(), "{op} in full");
    budget.fuel_used()
  };
  for (name, setup, op, least) in cases {
    for flat in [true, false] {
      let each = |size| {
        // What is done once, whatever the times, cancels out.
        let (few, more) = (
          spent(setup, op, size, 2, flat),
          spent(setup, op, size, 6, flat),
        );
        (more - few) as f64 / 4.0
      };
      let (small, large) = (16, 1600);
      let extra = (each(large) - each(small)) / (large - small) as f64;
      assert!(
        extra >= least * 0.98,
        "{name}, flat {flat}: {extra} for each, not {least}"
      );
    }
  }
}

/// What the loop counts by itself comes to what counting in full does, and
/// ends the same way, also for what generated programs do not write: values
/// that nest, assertions that fail, and texts of the host's over the limit.
/// The host's texts are only its own again afterwards.
#[test]
fn the_loop_counts_as_in_full() {
  let loops = |start: &str, body: &str| {
    format!("{start} 0 | Var(i) Repeat({{ {body} Math.Inc(i) }} times: 9)")
  };
  let programs = [
    loops(
      "{c: \"1.50000000000000000000000000000000000000000000\" n: 1} | Var(r)",
      "r.c | ToFloat | Push(all)",
    ),
    // A failure right after a text that was only lent.
    "{c: text n: 1} | Var(r) r.c | Assert.Is(text) [1 2] | Take(12)".into(),
    loops("{a: 1 n: [1 2]} | Var(r)", "{a: i n: r.n} | Update(r) r = held held.a | Count_(i)"),
    loops("{a: 1 b: 2 n: [1 2]} | Var(r)", "{a: i b: i n: r.n} | Update(r)"),
    loops("{a: 1 b: 2 n: [1 2]} | Var(r)", "{a: i b: i n: r.n} | Update(r) r | Push(all)"),
    loops("[1 2] = n", "{a: i b: n} | Push(all)"),
    loops("", "[i [i i]] | Push(all)"),
    loops("[] | Var(s)", "[i] | Push(s) s | Push(all)"),
    loops("{} | Var(t)", "i | ToString = k [i] | Update(t k) i | Update(t \"a key of some length\")"),
    "{n: (none | ToAny)} | Var(r) Repeat({ r | ToAny = v v | Update(r \"n\") } times: 70)".into(),
    "{n: (none | ToAny) a: 1} | Var(r) Repeat({ r | ToAny = v {n: v a: r.a} | Update(r) } times: 70)".into(),
    "[(none | ToAny)] | Var(s) Repeat({ s | ToAny = v [] | Var(w) v | Push(w) w | Update(s) } times: 70)".into(),
    loops("\"1.5000000000000000000000000000000000000\" = t", "t | ToFloat | Push(all)"),
    loops("", "text | Is(\"no\") | Push(all) text | Count | Push(all)"),
    loops("", "text | Assert.Is(text)"),
    loops("", "text | Assert.IsNot(\"another text, not as long\")"),
    "text | Assert.IsNot(text)".into(),
    "text | Assert.Is(\"another text, not as long\")".into(),
    "1.5 | Assert.Is(2.5)".into(),
    loops("{c: text n: 1} | Var(r)", "r.c | Assert.Is(text) r.c | Count | Push(all) {c: text n: i} | Update(r) r.c | Is(text) | Push(all)"),
    loops("{c: \"12\" n: 1} | Var(r)", "r.c | ToInt | Push(all) r.c | ToFloat | Push(all) i | ToString = q {c: q n: i} | Update(r)"),
    loops("\"\" | Var(s)", "text | AppendTo(s) [s text i] | String.Format | Push(all)"),
    loops("", "[text text] | String.Join | Push(all)"),
  ];
  for body in programs {
    // The one name that is not a shard: a read of the field alone.
    let body = body.replace(" | Count_(i)", " | Push(all)");
    let program = load(&format!(
      "@fn(Work input: Int output: Any params: {{}} uses: [m text] {{ [] | Var(all) {body} all | ToAny }})
@fn(Main input: None output: Any params: {{}} uses: [m text] {{ 1 | Work }})"
    ));
    let given: Arc<str> =
      Arc::from("a text of the host's, of sixty characters or more: here it is.");
    for flat in [true, false] {
      let (mut mesh, _) = compiled(
        &load("@fn(Main input: None output: Any params: {} {none | ToAny})"),
        64,
      )
      .unwrap();
      mesh.declare_var("text", Var::from_string(given.clone()), false);
      for f in &program.lowered.functions {
        mesh.add_function(f.clone());
      }
      let wire = mesh
        .compile("main", Type::none())
        .unwrap_or_else(|e| panic!("{e}: {body}"));
      mesh.set_flat_calls(flat);
      // Under the size of the text, about that of a few, and with room.
      for bytes in [40, 200, 700, 1 << 20] {
        let whole = fuel(1 << 30).limit_values(bytes);
        let first = format!("{:?}", run(&mut mesh, &wire, &whole));
        let in_full = fuel(1 << 30).limit_values(bytes).count_in_full();
        let second = format!("{:?}", run(&mut mesh, &wire, &in_full));
        assert_eq!(first, second, "{bytes}, flat {flat}: {body}");
        let spent = whole.fuel_used();
        assert_eq!(spent, in_full.fuel_used(), "{bytes}, flat {flat}: {body}");
        // With just enough, and with one unit less.
        let enough = run(&mut mesh, &wire, &fuel(spent).limit_values(bytes));
        // A value over the limit is measured first, which takes some too.
        if limit(&enough) != Some("out-of-fuel") || !first.contains("value-limit") {
          assert_eq!(first, format!("{enough:?}"), "{body}");
        }
        let short = run(&mut mesh, &wire, &fuel(spent - 1).limit_values(bytes));
        assert_eq!(
          limit(&short),
          Some("out-of-fuel"),
          "{bytes}: {body}: {short:?}"
        );
      }
      drop(mesh);
      drop(wire);
      assert_eq!(Arc::strong_count(&given), 1, "flat {flat}: {body}");
    }
  }
}

/// Fuel that does not pay for something large is found out before it is made:
/// here with a text of the host's, of 8 MB, and a value limit above that.
#[test]
fn what_is_not_paid_for_is_not_made() {
  for body in [
    "[text text] | String.Join | Count",
    "[text \"-\" text] | String.Format | Count",
    "\"\" | Var(s) text | AppendTo(s) s | Count",
    "\"\" | Var(s) text | PrependTo(s) s | Count",
    "text | String.ToUpper | Count",
    "text | StringToBytes | Count",
    "text | Slice(from: 1) | Count",
    "text | ToJson | Count",
    "Maybe({text | Fail} {Count} error: true silent: true)",
  ] {
    let program = load(&format!(
      "@fn(Main input: None output: Any params: {{}} uses: [text] {{ {body} | ToAny }})"
    ));
    let mut mesh = Mesh::new();
    mesh.declare_var("text", Var::string(&"a".repeat(8 << 20)), false);
    for f in &program.lowered.functions {
      mesh.add_function(f.clone());
    }
    mesh.add_wire(WireDef {
      name: "main".into(),
      looped: false,
      flow: vec![ShardDef::call("Main", vec![])],
    });
    let wire = mesh.compile("main", Type::none()).unwrap();
    let budget = fuel(2_000_000).limit_values(1 << 30);
    let (outcome, held) = peak(|| run(&mut mesh, &wire, &budget));
    assert_eq!(limit(&outcome), Some("out-of-fuel"), "{body}: {outcome:?}");
    assert!(held < 1 << 20, "{body}: {held} bytes");
  }
}

/// An evaluation records the largest value it made, so that a mesh with a
/// smaller limit does not take its result: nothing goes by it in the VM's loop.
#[test]
fn an_evaluation_records_the_values_of_its_loops() {
  for body in [
    "\"\" | Var(s) Repeat({ \"0123456789\" | AppendTo(s) } times: 300) s | Count",
    "[] | Var(s) Repeat({ 1 | Push(s) } times: 90) s | Count",
    "{} | Var(t) 0 | Var(i) Repeat({ i | ToString = k i | Update(t k) Math.Inc(i) } times: 60) t | Count",
    "\"0123456789\" | Var(s) Repeat({ [s s] | String.Format | Update(s) } times: 8) s | Count",
  ] {
    let text = format!("@fn(Main input: None output: Any params: {{}} {{ #( {body} ) | ToAny }})");
    let (mut mesh, _) = compiled(&load(&text), 64).unwrap();
    let limits = mesh.eval_limits();
    mesh.set_eval_limits(otter_core::compose_time::EvalLimits {
      value_bytes: 2000,
      ..limits
    });
    let err = mesh.compile("main", Type::none()).err().expect("too large");
    let code = err.diagnostic().map(|d| d.code);
    assert_eq!(code, Some("expansion-budget"), "{body}: {err}");
  }
}

/// Without a value limit the same programs would take what there is: that the
/// tests above mean something. One that stops by itself shows it.
#[test]
fn fuel_alone_does_not_bound_memory() {
  let body = "\"aaaaaaaa\" | Var(s) Repeat({ [s s] | String.Format | Update(s) } times: 20)";
  let program = load(&main_of(body));
  let (mut mesh, wire) = compiled(&program, 64).unwrap();
  let budget = fuel(1000);
  let (outcome, held) = peak(|| run(&mut mesh, &wire, &budget));
  assert!(matches!(outcome, Outcome::Completed(_)), "{outcome:?}");
  assert!(held > 8 << 20, "{held}");
}

/// What call sites keep for their next call is paid for: a tree of them would
/// hold gigabytes for a few units each.
#[test]
#[cfg_attr(miri, ignore = "millions of instructions")]
fn a_tree_of_kept_frames_is_paid_for() {
  let mut text = String::from(
    "@fn(F0 input: Int output: Int params: {} { Match([1 {2}] default: {Math.Add(1)}) })\n",
  );
  for i in 1..24 {
    let j = i - 1;
    text += &format!(
      "@fn(F{i} input: Int output: Int params: {{}} {{ F{j} | Match([-1 {{0}}] default: {{F{j}}}) }})\n"
    );
  }
  text += "@fn(Main input: None output: Any params: {} { 0 | F23 | ToAny })";
  let program = load(&text);
  let (mut mesh, wire) = compiled(&program, 64).unwrap();
  let budget = fuel(1_000_000).limit_values(64 << 10);
  let (outcome, held) = peak(|| run(&mut mesh, &wire, &budget));
  assert_eq!(limit(&outcome), Some("out-of-fuel"), "{outcome:?}");
  assert!(held <= PER_UNIT * 1_000_000 + ANYWAY, "{held}");
}

/// So is the flat stack, and the slots a call lets go of.
#[test]
#[cfg_attr(miri, ignore = "millions of instructions")]
fn wide_calls_are_paid_for() {
  let slots: String = (0..3000).map(|i| format!("t | Var(v{i}) ")).collect();
  let text = |call: &str| {
    format!(
      "@fn(Wide input: Int output: Int params: {{}} {{ = n  n | When({{IsMore(1000000)}} {{ n | ToString = t {slots} }})  n | If({{IsLessEqual(0)}} {{0}} {{ n | Math.Subtract(1) | Wide }}) }})
@fn(Main input: None output: Any params: {{}} {{ {call}  none | ToAny }})"
    )
  };
  for flat in [true, false] {
    // Deep: the slots of a hundred calls at once are 9.6 MB.
    let program = load(&text("5000 | Wide"));
    let (mut mesh, wire) = compiled(&program, 10_000).unwrap();
    mesh.set_flat_calls(flat);
    let budget = fuel(1_000_000).limit_values(64 << 10);
    let (outcome, held) = peak(|| run(&mut mesh, &wire, &budget));
    assert_eq!(
      limit(&outcome),
      Some("out-of-fuel"),
      "flat {flat}: {outcome:?}"
    );
    // The step that is refused was not taken; a frame of the engine's is
    // built, then paid for.
    assert!(held <= 2 * 1_000_000 + (512 << 10), "flat {flat}: {held}");
    // Often: a call for a handful of units may not let go of 3,000 slots.
    let program = load(&text("Repeat({ 0 | Wide } forever: true)"));
    let (mut mesh, wire) = compiled(&program, 64).unwrap();
    mesh.set_flat_calls(flat);
    let started = std::time::Instant::now();
    let budget = fuel(1_000_000).limit_values(64 << 10);
    let outcome = run(&mut mesh, &wire, &budget);
    assert_eq!(limit(&outcome), Some("out-of-fuel"), "{outcome:?}");
    let slow = std::time::Duration::from_secs(if cfg!(debug_assertions) { 10 } else { 1 });
    assert!(
      started.elapsed() < slow,
      "flat {flat}: {:?}",
      started.elapsed()
    );
  }
}

/// A composite of a host's that turns every failure of its flow into none.
mod host {
  use otter_core::describe::{Forms, OutputDesc, ParamDecl, Params, Requirement, ShardDesc};
  use otter_core::flow::CompiledFlow;
  use otter_core::{ActivationCtx, Args, ComposeCtx, Composed, ControlShard, ControlStep};
  use otter_core::{Result, ShardType, Type, Var};

  static PARAMS: &[ParamDecl] = &[ParamDecl::new(
    "action",
    "",
    Forms::FLOW,
    &[],
    Requirement::Required,
  )];
  pub static CATCHES: ShardType = ShardType::new(ShardDesc {
    params: Params::Declared(PARAMS),
    output: OutputDesc::Fixed(otter_core::describe::TypeName::None),
    effects: otter_core::signature::Effects::NONE,
    lifetime: otter_core::signature::Lifetime::Stateless,
    ..ShardDesc::undocumented("Catches", 1)
  })
  .controlled_by::<Catches>();

  pub struct Catches;

  impl ControlShard for Catches {
    type Compiled = Vec<CompiledFlow>;
    type State = ();
    const NAME: &'static str = "Catches";

    fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<Vec<CompiledFlow>>> {
      let input = ctx.input();
      let flow = ctx.compose_flow_conditional(args.flow("action").expect("decoded"), input)?;
      Ok(Composed {
        compiled: vec![flow],
        output: Type::none(),
      })
    }

    fn flows(compiled: &Vec<CompiledFlow>) -> &[CompiledFlow] {
      compiled
    }

    fn resume(
      _: &Vec<CompiledFlow>,
      (): &mut (),
      _: &mut ActivationCtx<'_>,
      input: &Var,
      completion: Option<Result<Var>>,
    ) -> Result<ControlStep> {
      Ok(match completion {
        None => ControlStep::Enter(0, input.clone()),
        Some(_) => ControlStep::Complete(Var::None),
      })
    }
  }
}

/// Nothing in a program catches the end of its run: not `Maybe`, with or
/// without another flow to go on with, in a loop or a call, nor a composite of
/// the host's. An ordinary failure they catch as ever.
#[test]
fn nothing_catches_a_limit() {
  let ends = "Repeat({1} forever: true)";
  let ways = [
    "Maybe({ACTION} silent: true)",
    "Maybe({ACTION})",
    "Maybe({ACTION} {2} silent: true)",
    "Maybe({ACTION} {ToString} error: true silent: true)",
    "Maybe({Maybe({ACTION} silent: true)} silent: true)",
    "Repeat({ Maybe({ACTION} silent: true) } times: 3)",
    "Maybe({1 | Calls} silent: true)",
    "Catches({ACTION})",
    "Maybe({Catches({ACTION})} {2} silent: true)",
  ];
  let program = |way: &str, action: &str| {
    load(&format!(
      "@fn(Calls input: Int output: Int params: {{}} {{ {action}  1 }})
@fn(Main input: None output: Any params: {{}} {{ {}  none | ToAny }})",
      way.replace("ACTION", action)
    ))
  };
  for way in ways {
    let caught = program(way, "\"no\" | Fail");
    let (mut mesh, wire) = compiled(&caught, 64).unwrap();
    let outcome = run(&mut mesh, &wire, &fuel(10_000));
    assert!(
      matches!(outcome, Outcome::Completed(_)),
      "{way}: {outcome:?}"
    );

    let endless = program(way, ends);
    let (mut mesh, wire) = compiled(&endless, 64).unwrap();
    // At every unit: also as the last thing the run does.
    for units in (1..200).chain([10_000]) {
      let budget = fuel(units);
      let outcome = run(&mut mesh, &wire, &budget);
      assert_eq!(limit(&outcome), Some("out-of-fuel"), "{way}, {units}");
      assert_eq!(budget.fuel_used(), units + 1, "{way}: went on");
    }
    let cancel = otter_core::CancelToken::default();
    cancel.cancel();
    for budget in [
      Budget {
        cancel: Some(cancel),
        ..Default::default()
      },
      Budget {
        deadline: Some(std::time::Instant::now()),
        ..Default::default()
      },
    ] {
      let outcome = run(&mut mesh, &wire, &budget.start());
      let cancelled = matches!(outcome, Outcome::Failed(otter_core::Error::Cancelled));
      assert!(cancelled, "{way}: {outcome:?}");
    }
    if way.contains("Catches") || !way.contains("silent") {
      // These may not run under a value limit at all.
      let budget = fuel(1000).limit_values(1000);
      let outcome = run(&mut mesh, &wire, &budget);
      assert_eq!(limit(&outcome), Some("uncounted-shard"), "{way}");
      assert_eq!(budget.fuel_used(), 0, "{way}");
      continue;
    }
    // The same with a value limit on.
    for units in (1..200).chain([10_000]) {
      let budget = fuel(units).limit_values(1000);
      let outcome = run(&mut mesh, &wire, &budget);
      assert_eq!(limit(&outcome), Some("out-of-fuel"), "{way}, {units}");
      assert!(budget.fuel_used() > units, "{way}: not out of fuel");
    }
    let budget = Budget {
      deadline: Some(std::time::Instant::now()),
      ..Default::default()
    };
    let outcome = run(&mut mesh, &wire, &budget.start().limit_values(1000));
    let cancelled = matches!(outcome, Outcome::Failed(otter_core::Error::Cancelled));
    assert!(cancelled, "{way}: {outcome:?}");
    let (mut mesh, wire) = compiled(&caught, 64).unwrap();
    let outcome = run(&mut mesh, &wire, &fuel(10_000).limit_values(1000));
    assert!(
      matches!(outcome, Outcome::Completed(_)),
      "{way}: {outcome:?}"
    );
    // Nor is a value over the limit, made, grown, compared or printed: and the
    // run is over there, whatever the fuel left.
    for large in [
      "\"a\" | String.PadEnd(width: 1001)",
      "\"a\" | String.PadEnd(width: 600) = t [t t] | String.Join",
      "\"a\" | String.PadEnd(width: 600) = t t | Var(u) t | AppendTo(u)",
      "[] | Var(s) Repeat({ 1 | Push(s) } times: 32)",
      "\"a\" | String.PadEnd(width: 600) = t [t t] = u u | Is(u)",
      "\"a\" | String.PadEnd(width: 600) = t [t t] | ToJson",
      "none | ToAny | Var(v) Repeat({ [v] | ToAny | Update(v) } times: 70)",
    ] {
      let program = program(way, large);
      let (mut mesh, wire) = compiled(&program, 64).unwrap_or_else(|e| panic!("{large}: {e}"));
      for flat in [true, false] {
        mesh.set_flat_calls(flat);
        let budget = fuel(1_000_000).limit_values(1000);
        let outcome = run(&mut mesh, &wire, &budget);
        assert_eq!(
          limit(&outcome),
          Some("value-limit"),
          "{way}: {large}: {outcome:?}"
        );
        assert!(budget.fuel_used() < 10_000, "{way}: {large} went on");
      }
    }
  }
}

/// A reload may bring a shard that does not count: looked at again.
#[test]
fn a_reload_is_looked_at_again() {
  let program = |body: &str| {
    load(&format!(
      "@fn(Work input: Int output: Int params: {{}} {{ {body} }})
@fn(Again input: Int output: Int params: {{}} {{ = n  n | If({{Is(0)}} {{1 | Work}} {{ n | Math.Subtract(1) | Again }}) }})
@fn(Loop input: None output: Int params: {{}} {{ 2 | Again }})"
    ))
  };
  let wires = |mesh: &mut Mesh, program: &Program| {
    for f in &program.lowered.functions {
      mesh.add_function(f.clone());
    }
    mesh.add_wire(WireDef {
      name: "looping".into(),
      looped: true,
      flow: vec![ShardDef::call("Loop", vec![])],
    });
    mesh.compile("looping", Type::none()).unwrap()
  };
  let mut mesh = Mesh::new();
  let wire = wires(&mut mesh, &program("Math.Add(1)"));
  let id = mesh.spawn(&wire, Var::None).unwrap();
  let budget = fuel(1_000_000).limit_values(1000);
  for _ in 0..3 {
    assert_eq!(mesh.tick_budgeted(&budget), 1);
  }
  let mut next = mesh.revision();
  // As many effects as before: `Remove` has none, and does not count.
  wires(
    &mut next,
    &program("= n [1 2] | Var(s) Remove(s {Is(1)}) n"),
  );
  mesh.install_revision(next, &Default::default());
  assert_eq!(mesh.tick_budgeted(&budget), 0);
  let outcome = mesh.take_outcome(id).expect("ended");
  assert_eq!(limit(&outcome), Some("uncounted-shard"), "{outcome:?}");
}

/// The limits hold over all ticks of a run and all its instances together.
#[test]
fn a_run_of_many_ticks_and_instances_has_one_budget() {
  let program = load(
    "@fn(Main input: None output: Any params: {} { [] | Var(s) Repeat({ [1 2 3] | Push(s) Pause } forever: true) none | ToAny })",
  );
  let (mut mesh, wire) = compiled(&program, 64).unwrap();
  let budget = fuel(20_000).limit_values(1 << 20);
  let ids: Vec<_> = (0..3)
    .map(|_| mesh.spawn(&wire, Var::None).unwrap())
    .collect();
  let (ticks, held) = peak(|| {
    let mut ticks = 0;
    while mesh.tick_budgeted(&budget) > 0 {
      ticks += 1;
    }
    ticks
  });
  assert!(ticks > 10, "{ticks}");
  assert!(held < PER_UNIT * 20_000 + ANYWAY, "{held}");
  for id in ids {
    let outcome = mesh.take_outcome(id).expect("ended");
    assert_eq!(limit(&outcome), Some("out-of-fuel"));
  }
}

/// The storage of a value made of one piece: its bytes, and where it is.
fn storage(value: &Var) -> Option<(usize, usize)> {
  match value {
    Var::String(s) => Some((s.len(), s.as_ptr().addr())),
    Var::Bytes(b) => Some((b.len(), b.as_ptr().addr())),
    Var::Seq(items) => Some((std::mem::size_of_val(&items[..]), items.as_ptr().addr())),
    _ => None,
  }
}

type Pieces = std::collections::HashSet<(usize, usize)>;

/// The storage of a value and of all in it.
fn pieces(value: &Var, all: &mut Pieces) {
  all.extend(storage(value));
  match value {
    Var::Seq(items) => items.iter().for_each(|item| pieces(item, all)),
    Var::Table(table) => table.values().for_each(|item| pieces(item, all)),
    _ => {}
  }
}

/// What a parameter may be given, by its declaration alone.
fn arguments(decl: &otter_core::describe::ParamDecl) -> Vec<otter_core::ParamValue> {
  use otter_core::ParamValue;
  use otter_core::describe::Forms;
  let mut all = Vec::new();
  if decl.forms.contains(Forms::LITERAL) {
    all.extend(
      [
        Var::Int(0),
        Var::Int(2),
        Var::Int(3000),
        Var::Float(1.5),
        Var::Bool(true),
        Var::string("a"),
        Var::string(","),
        Var::string("a text of some length, put in for each"),
        Var::seq(vec![Var::Int(1), Var::Int(2)]),
        Var::seq(vec![Var::string("a")]),
        Var::None,
      ]
      .map(ParamValue::Value),
    );
  }
  if decl.forms.contains(Forms::VARIABLE) {
    all.extend(
      ["list", "texts", "text", "bytes", "table", "count", "new"]
        .map(|v| ParamValue::Var(v.into())),
    );
  }
  if decl.forms.contains(Forms::FLOW) {
    all.push(ParamValue::Flow(vec![ShardDef::new(
      &shards::checks::PASS,
      vec![],
    )]));
    all.push(ParamValue::Flow(vec![ShardDef::new(
      &shards::CONST,
      vec![ParamValue::Value(Var::Bool(true))],
    )]));
  }
  if decl.forms.contains(Forms::CASES) {
    let one = |v| ShardDef::new(&shards::CONST, vec![ParamValue::Value(v)]);
    all.push(ParamValue::Cases(vec![(Var::None, vec![one(Var::Int(1))])]));
  }
  all
}

/// Every shard of the core's catalog that a value limit lets run, given small
/// and large values of each kind and what its parameters declare: with room it
/// does what it does without a limit, holds no more than it pays for, and a
/// limit one byte under what it makes stops it.
#[test]
#[cfg_attr(miri, ignore = "thousands of programs")]
fn every_counted_shard_counts() {
  use otter_core::describe::{Params, Requirement};
  use otter_core::{Arg, ParamValue};
  let n = if cfg!(debug_assertions) { 100 } else { 4000 };
  let texts = Var::seq((0..n).map(|i| Var::string(&i.to_string())).collect());
  let inputs = [
    Var::None,
    Var::Bool(true),
    Var::Int(7),
    Var::Int(1_000_000_000_000),
    Var::Int(-1_000_000_000_000),
    Var::Float(1.5),
    Var::float2(1.0, 2.0),
    Var::float3(1.0, 2.0, 3.0),
    Var::float4(1.0, 2.0, 3.0, 4.0),
    Var::seq(vec![Var::Bool(true); 3]),
    Var::seq(vec![Var::float2(1.0, 2.0); 3]),
    Var::seq(vec![Var::float3(1.0, 2.0, 3.0); 3]),
    Var::seq(vec![Var::float4(1.0, 2.0, 3.0, 4.0); 3]),
    Var::string("12"),
    Var::string(" 1.5 "),
    Var::string("2026-12-29"),
    Var::string(&"ab,".repeat(n)),
    Var::string(&"00ff".repeat(n)),
    Var::string(&" \"\n".repeat(n)),
    Var::string(&"ΐ".repeat(n)),
    Var::string(&format!("[{}1]", "[\"a\\n\"],".repeat(n))),
    Var::string(&"%20".repeat(n)),
    Var::bytes(b"\x01"),
    Var::bytes(&vec![1; 4 * n]),
    Var::bytes(&vec![0xff; 4 * n]),
    Var::seq((0..n as i64).map(|i| Var::Int(i % 200)).collect()),
    Var::seq(vec![Var::Float(1.5), Var::Float(2.5)]),
    texts.clone(),
    Var::seq(vec![Var::bytes(&[7; 100]); n / 10]),
    Var::seq(vec![Var::table([("a", Var::Int(1))]); n / 10]),
    Var::table((0..n / 10).map(|i| (format!("k{i}"), Var::Int(1)))),
  ];
  let mut given_to_all = Pieces::new();
  inputs.iter().for_each(|v| pieces(v, &mut given_to_all));
  // Of a shard: whether it gave a value nowhere, or composed nowhere.
  let of = |ty: &'static otter_core::ShardType| {
    let Params::Declared(decls) = ty.desc.params else {
      return (false, false);
    };
    // Each required parameter with each value, then each other one by itself.
    let mut calls = vec![Vec::new()];
    for decl in decls {
      let given = |call: &Vec<Arg>, value: ParamValue| {
        let mut call = call.clone();
        call.push(match decl.requirement {
          Requirement::Variadic => Arg::pos(value),
          _ => Arg::named(decl.name, value),
        });
        call
      };
      let with = calls
        .iter()
        .flat_map(|call| arguments(decl).into_iter().map(|v| given(call, v)))
        .collect::<Vec<_>>();
      match decl.requirement {
        Requirement::Required => calls = with,
        _ => calls.extend(with),
      }
      calls.truncate(if cfg!(debug_assertions) { 120 } else { 400 });
    }
    let (mut ran, mut counted, mut composed) = (0, false, false);
    for call in calls {
      for input in &inputs {
        let mut mesh = Mesh::new();
        let set = |mesh: &mut Mesh| {
          mesh.set_var("list", Var::seq(vec![Var::Int(1); n]));
          mesh.set_var("texts", texts.clone());
          mesh.set_var("count", Var::Int(1));
          mesh.set_var("text", Var::string(&"a".repeat(100)));
          mesh.set_var("bytes", Var::bytes(&[1; 100]));
          mesh.set_var("table", Var::table([("a", Var::Int(1))]));
        };
        mesh.declare_var("list", Var::seq(vec![Var::Int(1)]), true);
        mesh.declare_var("texts", Var::seq(vec![Var::string("a")]), true);
        mesh.declare_var("text", Var::string("a"), true);
        mesh.declare_var("bytes", Var::bytes(b"a"), true);
        mesh.declare_var("table", Var::table([("a", Var::Int(1))]), true);
        mesh.declare_var("count", Var::Int(1), true);
        mesh.declare_var("input", input.clone(), false);
        mesh.add_wire(WireDef {
          name: "main".into(),
          looped: false,
          flow: vec![
            ShardDef::new(&shards::GET, vec![ParamValue::Var("input".into())]),
            ShardDef::with_args(ty, call.clone()),
          ],
        });
        let Ok(wire) = mesh.compile("main", Type::none()) else {
          continue;
        };
        composed = true;
        if wire.flow.analysis.uncounted_shard().is_some() {
          break;
        }
        counted = true;
        let what = || {
          format!(
            "{} {:.200} of {:.60}",
            ty.name(),
            format!("{call:?}"),
            format!("{input:?}")
          )
        };
        let names = ["list", "texts", "text", "bytes"];
        set(&mut mesh);
        let mut were = given_to_all.clone();
        for name in names {
          pieces(&mesh.get_var(name).expect("declared"), &mut were);
        }
        let free = run_a_while(&mut mesh, &wire, &fuel(200_000));
        let Some(Outcome::Completed(output)) = free else {
          continue;
        };
        ran += 1;
        // What it made: its output, unless that is something it was given, and
        // what a variable became.
        let mut given = were;
        for arg in &call {
          if let ParamValue::Value(v) = &arg.value {
            pieces(v, &mut given);
          }
        }
        let mut made = storage(&output).filter(|s| !given.contains(s)).map(|s| s.0);
        // A sequence of the host's that grows in place takes room for as many
        // again, and has the old storage beside it while it moves.
        let mut room_to_grow = 0;
        for (name, before) in names.into_iter().zip([
          n * std::mem::size_of::<Var>(),
          n * std::mem::size_of::<Var>(),
          100,
          100,
        ]) {
          let now = storage(&mesh.get_var(name).expect("declared"))
            .filter(|s| !given.contains(s))
            .map(|s| s.0);
          if now.is_some() {
            room_to_grow = 2 * before;
          }
          made = made.max(now.filter(|now| *now > before));
        }
        set(&mut mesh);
        let room = fuel(1 << 40).limit_values(1 << 30);
        let (limited, held) = peak(|| run(&mut mesh, &wire, &room));
        let Outcome::Completed(limited) = limited else {
          panic!("{}: {limited:?}", what());
        };
        if !ty.desc.effects.time {
          assert_eq!(limited, output, "{}", what());
        }
        let spent = room.fuel_used() as usize;
        assert!(
          held <= PER_UNIT * spent + room_to_grow + 3000,
          "{}: held {held} for {spent}",
          what()
        );
        if let Some(made) = made.filter(|made| *made > 0) {
          set(&mut mesh);
          let tight = fuel(1 << 40).limit_values(made - 1);
          let outcome = run(&mut mesh, &wire, &tight);
          assert_eq!(
            limit(&outcome),
            Some("value-limit"),
            "{}: made {made}",
            what()
          );
        }
      }
    }
    (counted && ran == 0, !composed)
  };
  let next = std::sync::atomic::AtomicUsize::new(0);
  let work = || {
    let mut found = Vec::new();
    while let Some(ty) =
      shards::CATALOG.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
    {
      found.push((ty.name(), of(ty)));
    }
    found
  };
  let mut found: Vec<(&str, (bool, bool))> = if cfg!(target_family = "wasm") {
    work()
  } else {
    std::thread::scope(|scope| {
      let running: Vec<_> = (0..8).map(|_| scope.spawn(work)).collect();
      running
        .into_iter()
        .flat_map(|t| t.join().expect("counts"))
        .collect()
    })
  };
  found.sort();
  let names = |pick: fn(&(bool, bool)) -> bool| {
    let named = found.iter().filter(|(_, of)| pick(of));
    named.map(|(name, _)| *name).collect::<Vec<_>>()
  };
  // These give no value here: two never do, one loops on what is always true.
  assert_eq!(names(|of| of.0), ["Fail", "Stop", "While"]);
  // These want more than values: pairs, a function's block, an instance.
  let known = [
    "Cond",
    "IsRunning",
    "Peek",
    "Run",
    "Spawn",
    "Table.Make",
    "Wait",
  ];
  assert_eq!(names(|of| of.1), known);
}

/// A frame is paid for before it is built, however wide: nothing of it is made
/// when the fuel does not do.
#[test]
fn a_frame_is_paid_for_before_it_is_built() {
  let slots: String = (0..3000).map(|i| format!("n | Var(v{i}) ")).collect();
  // `Pause` keeps both off the flat stack.
  let call = format!(
    "@fn(Wide input: Int output: Int params: {{}} {{ = n  Pause {slots} n }})
@fn(Main input: None output: Any params: {{}} {{ 1 | Wide | ToAny }})"
  );
  let nodes = "Maybe({Pause 2} silent: true) ".repeat(1500);
  let block = format!(
    "@fn(Calls input: Int output: Int params: {{act: Flow(input: Int output: Int)}} {{ Pause Run(act) }})
@fn(Main input: None output: Any params: {{}} {{ 1 | Calls(act: {{ {nodes} }}) | ToAny }})"
  );
  // The slots of the one, and the frame each `Maybe` of the other has.
  for (what, text, least) in [("a call", call, 3000 * 32), ("a block", block, 1500 * 250)] {
    let (mut mesh, wire) = compiled(&load(&text), 64).unwrap_or_else(|e| panic!("{what}: {e}"));
    let go = |mesh: &mut Mesh, budget: &RunBudget| {
      let id = mesh.spawn(&wire, Var::None).unwrap();
      while mesh.outcome(id).is_none() {
        mesh.tick_budgeted(budget);
      }
      mesh.take_outcome(id).unwrap()
    };
    // Once with room: what the wire itself keeps is there then.
    let roomy = fuel(1 << 40).limit_values(1 << 20);
    let (outcome, whole) = peak(|| go(&mut mesh, &roomy));
    assert!(
      matches!(outcome, Outcome::Completed(_)),
      "{what}: {outcome:?}"
    );
    let spent = roomy.fuel_used();
    assert!(spent > least, "{what}: {spent}, not {least}");
    let little = fuel(1000).limit_values(1 << 20);
    let (outcome, held) = peak(|| go(&mut mesh, &little));
    assert_eq!(limit(&outcome), Some("out-of-fuel"), "{what}: {outcome:?}");
    // What working out the sum takes: a pointer for each of its flows.
    assert!(held < 32 << 10, "{what}: held {held} of {whole}");
  }
}

/// Reading JSON under a limit: a value nests no deeper than one that is made,
/// and what a text says is paid for before it is unescaped.
#[test]
fn json_is_paid_for_as_it_is_read() {
  let read = |text: &str, units: u64, bytes: usize| {
    let program =
      load("@fn(Main input: None output: Any params: {} uses: [text] { text | FromJson })");
    let mut mesh = Mesh::new();
    mesh.declare_var("text", Var::string(text), false);
    for f in &program.lowered.functions {
      mesh.add_function(f.clone());
    }
    mesh.add_wire(WireDef {
      name: "main".into(),
      looped: false,
      flow: vec![ShardDef::call("Main", vec![])],
    });
    let wire = mesh.compile("main", Type::none()).unwrap();
    peak(|| run(&mut mesh, &wire, &fuel(units).limit_values(bytes)))
  };
  for (open, close) in [("[", "]"), ("{\"a\":", "}")] {
    let nested = |n: usize| format!("{}1{}", open.repeat(n), close.repeat(n));
    // The number is a level too.
    let (outcome, _) = read(&nested(63), 1 << 40, 1 << 20);
    assert!(matches!(outcome, Outcome::Completed(_)), "{outcome:?}");
    for n in [64, 100, 200] {
      let (outcome, _) = read(&nested(n), 1 << 40, 1 << 20);
      assert_eq!(limit(&outcome), Some("value-limit"), "{n}: {outcome:?}");
    }
  }
  if cfg!(miri) {
    return; // Texts of megabytes, and nothing unsafe reads them.
  }
  let long = "a".repeat(8 << 20);
  for text in [
    format!("\"{long}\""),
    format!("{{\"{long}\": 1}}"),
    format!("[1, \"\\n{long}\"]"),
    format!("\"{}\"", "\\u0041".repeat(1 << 20)),
  ] {
    let units = text.len() as u64 / 16 + 100_000;
    let (outcome, held) = read(&text, units, 1 << 30);
    assert_eq!(limit(&outcome), Some("out-of-fuel"));
    assert!(held < PER_UNIT * units as usize, "{held} for {units}");
    let (outcome, held) = read(&text, 1 << 40, 100_000);
    assert_eq!(limit(&outcome), Some("value-limit"));
    assert!(held < 600_000, "{held}");
  }
}

/// Measuring a value goes as far as the fuel at hand pays for. One that a
/// program makes was looked at, and paid for, when it was made; not one that
/// the host gives: here 26 pairs, each of the one before, 67 million values.
#[test]
#[cfg_attr(miri, ignore = "it is about time")]
fn a_value_is_measured_as_far_as_the_fuel_goes() {
  let with = |value: &Var, op: &str, budget: &RunBudget| {
    let program = load(&format!(
      "@fn(Main input: None output: Any params: {{}} uses: [given] {{ {op}  none | ToAny }})"
    ));
    let mut mesh = Mesh::new();
    mesh.declare_var("given", value.clone(), false);
    for f in &program.lowered.functions {
      mesh.add_function(f.clone());
    }
    mesh.add_wire(WireDef {
      name: "main".into(),
      looped: false,
      flow: vec![ShardDef::call("Main", vec![])],
    });
    let wire = mesh.compile("main", Type::none()).unwrap();
    let started = std::time::Instant::now();
    let outcome = run(&mut mesh, &wire, budget);
    (outcome, started.elapsed())
  };
  let mut shared = Var::Int(1);
  for _ in 0..26 {
    shared = Var::seq(vec![shared.clone(), shared]);
  }
  for op in [
    "given | ToJson",
    "given | ToJson(indent: 4)",
    "given | ToString",
    "given | Is(given)",
    "given | Assert.Is(given)",
    "[given] | String.Format",
    "given | ToAny | Match([1 {1}] default: {2})",
    "[given] = in given | IsAny(in)",
    "[given] | IndexOf(given)",
    "given | Sort",
  ] {
    let budget = fuel(5000).limit_values(usize::MAX);
    let (outcome, took) = with(&shared, op, &budget);
    assert_eq!(limit(&outcome), Some("out-of-fuel"), "{op}: {outcome:?}");
    assert!(
      took < std::time::Duration::from_millis(50),
      "{op}: {took:?}"
    );
  }
  // What was looked at before it fails is paid for: it may be caught.
  let mut items = vec![Var::Int(1); 100_000];
  items.push(Var::bytes(b"a"));
  let items = Var::seq(items);
  let budget = fuel(1 << 40).limit_values(1 << 30);
  let (outcome, _) = with(&items, "Maybe({given | ToJson} silent: true)", &budget);
  assert!(matches!(outcome, Outcome::Completed(_)), "{outcome:?}");
  assert!(budget.fuel_used() > 100_000, "{}", budget.fuel_used());
}

fn seeds() -> std::ops::Range<u64> {
  match std::env::var("LIMIT_SEEDS") {
    Ok(range) => {
      let (from, to) = range.split_once("..").expect("FROM..TO");
      from.parse().expect("a number")..to.parse().expect("a number")
    }
    Err(_) if cfg!(miri) => 0..4,
    Err(_) => 0..if cfg!(debug_assertions) { 200 } else { 4000 },
  }
}

#[derive(Default)]
struct Seen {
  invalid: u64,
  long: u64,
  alike: u64,
  failed: u64,
  cut: u64,
  worst: f64,
}

/// Programs that need more than this, in fuel or in one value, are left out.
const ROOM: u64 = 16 << 20;

/// A generated program with a value limit it does not reach and without: the
/// same value or failure and the same mesh, in each way it can run. Then with
/// limits it does reach, holding no more than they allow.
fn compare(seed: u64, seen: &mut Seen) {
  let text = programs::generate_counted(seed);
  let program = load(&text);
  let depth = if seed.is_multiple_of(5) { 3 } else { 64 };
  for (flat, literal) in [(true, false), (false, false), (true, true)] {
    let Ok((mut mesh, wire)) = compiled(&program, depth) else {
      seen.invalid += 1;
      return;
    };
    mesh.set_flat_calls(flat);
    Mesh::set_literal_code(literal);
    let mut go = |budget: &RunBudget| {
      mesh.set_var("m", Var::Int(0));
      let outcome = run(&mut mesh, &wire, budget);
      let shown = match &outcome {
        Outcome::Completed(v) => format!("{v:?}"),
        other => format!("{other:?}"),
      };
      (limit(&outcome), (shown, mesh.get_var("m")))
    };
    // With the limits first: some programs double a text in loops inside
    // loops, and would take all the memory there is without.
    let roomy = fuel(ROOM).limit_values(ROOM as usize);
    let ((ended, with), held) = peak(|| go(&roomy));
    if ended.is_some() {
      seen.long += 1;
      break;
    }
    let free = fuel(ROOM);
    let (ended, without) = go(&free);
    assert_eq!(ended, None, "seed {seed}: {without:?}\n{text}");
    assert_eq!(with, without, "seed {seed}, flat {flat}, {literal}\n{text}");
    seen.alike += 1;
    seen.failed += u64::from(with.0.contains("Failed"));
    let spent = roomy.fuel_used();
    // The loop counts the simple cases by itself what counting them in full
    // comes to.
    let in_full = fuel(ROOM).limit_values(ROOM as usize).count_in_full();
    let full = go(&in_full);
    assert_eq!(full, (None, with.clone()), "seed {seed}, in full\n{text}");
    assert_eq!(in_full.fuel_used(), spent, "seed {seed}, in full\n{text}");
    let within = |held: usize, spent: u64| {
      let bound = PER_UNIT * spent as usize + ANYWAY;
      assert!(held <= bound, "seed {seed}: {held} for {spent}\n{text}");
      held.saturating_sub(ANYWAY) as f64 / spent as f64
    };
    seen.worst = seen.worst.max(within(held, spent));
    let cuts = if cfg!(miri) { 2 } else { 12 };
    for i in 1..cuts {
      let units = spent * i / cuts;
      let tight = fuel(units).limit_values(if i % 2 == 0 { 256 } else { 1 << 24 });
      let ((ended, got), held) = peak(|| go(&tight));
      match ended {
        None => assert!(got.0.contains("Failed"), "seed {seed}: {got:?}\n{text}"),
        Some(code) => assert_ne!(code, "uncounted-shard", "seed {seed}\n{text}"),
      }
      within(held, units);
      let most = if i % 2 == 0 { 256 } else { 1 << 24 };
      let in_full = fuel(units).limit_values(most).count_in_full();
      assert_eq!(go(&in_full), (ended, got), "seed {seed}, {units}\n{text}");
      if ended != Some("out-of-fuel") {
        assert_eq!(
          in_full.fuel_used(),
          tight.fuel_used(),
          "seed {seed}, {units}\n{text}"
        );
      }
      seen.cut += 1;
    }
    // And the mesh is as good as before.
    let again = fuel(ROOM).limit_values(ROOM as usize);
    assert_eq!(go(&again).1, without, "seed {seed}, again\n{text}");
    if flat && !literal {
      assert_eq!(
        again.fuel_used(),
        spent,
        "seed {seed}: another count\n{text}"
      );
    }
  }
  Mesh::set_literal_code(false);
}

#[test]
fn a_limit_that_is_not_reached_changes_nothing() {
  let seeds = seeds();
  let next = std::sync::atomic::AtomicU64::new(seeds.start);
  let work = || {
    let mut seen = Seen::default();
    loop {
      let seed = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
      if seed >= seeds.end {
        return seen;
      }
      if cfg!(miri) {
        println!("seed {seed}");
      }
      compare(seed, &mut seen);
    }
  };
  let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(8));
  let all: Vec<Seen> = if cfg!(target_family = "wasm") {
    vec![work()]
  } else {
    std::thread::scope(|scope| {
      let running: Vec<_> = (0..threads).map(|_| scope.spawn(work)).collect();
      running
        .into_iter()
        .map(|t| t.join().expect("agrees"))
        .collect()
    })
  };
  let sum = |of: fn(&Seen) -> u64| all.iter().map(of).sum::<u64>();
  let (invalid, long, alike) = (sum(|s| s.invalid), sum(|s| s.long), sum(|s| s.alike));
  let worst = all.iter().map(|s| s.worst).fold(0.0, f64::max);
  println!(
    "seeds {seeds:?}: {alike} runs alike, {} of them failed, {} cut short, {long} too long, {invalid} not valid; at most {worst:.2} bytes for a unit",
    sum(|s| s.failed),
    sum(|s| s.cut)
  );
  let count = seeds.end - seeds.start;
  if count >= 100 {
    assert!(
      (invalid + long) * 3 < count,
      "{invalid} and {long} of {count}"
    );
    // One the limits ended for no reason would be among these.
    assert!(long * 30 < count, "{long} too long of {count}");
    assert!(sum(|s| s.failed) > 0 && sum(|s| s.cut) > count);
  }
}
