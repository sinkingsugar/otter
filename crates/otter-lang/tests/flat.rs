//! Calls on the flat stack against calls on engine frames
//! (docs/runtime-recovery.md §3): generated programs of functions that call
//! themselves and each other must give the same value, the same failure and
//! the same mesh state on both, and spend the same fuel, stopped at any
//! point of it. Which path a program took is counted, so that a flat stack
//! that refuses everything does not pass.
//!
//! `FLAT_SEEDS=0..100000 cargo test --release -p otter-lang --test flat`
//! runs more of them.

use std::sync::Arc;

use otter_core::compose::CompiledWire;
use otter_core::{Budget, Catalog, Mesh, Outcome, ShardDef, Var, WireDef, shards};
use otter_lang::{MemoryFiles, Program, Source};

#[path = "common/programs.rs"]
mod programs;
use programs::generate;

fn catalog() -> Catalog {
  Catalog::new(&[shards::CATALOG]).expect("the core catalog")
}

/// A mesh with the program's functions, the mesh variables `m` and `q`, and
/// a wire that is the program's root code.
fn mesh(text: &str, depth: usize) -> Mesh {
  mesh_of(&load(text).unwrap_or_else(|d| panic!("{d}\n{text}")), depth)
}

fn load(text: &str) -> Result<Program, String> {
  let source = Source::new("t.otr", text);
  Program::load_with(
    source,
    &catalog(),
    &Default::default(),
    &MemoryFiles::default(),
  )
  .map_err(|(_, d)| format!("{d:?}"))
}

fn mesh_of(program: &Program, depth: usize) -> Mesh {
  let mut mesh = Mesh::new();
  mesh.declare_var("m", Var::Int(0), true);
  mesh.declare_var("q", numbers([7, 8, 9]), true);
  mesh.set_max_call_depth(depth);
  for f in &program.lowered.functions {
    mesh.add_function(f.clone());
  }
  mesh.add_wire(main_wire());
  mesh
}

fn main_wire() -> WireDef {
  WireDef {
    name: "main".into(),
    looped: false,
    flow: vec![ShardDef::call("Main", vec![])],
  }
}

fn numbers(n: impl IntoIterator<Item = i64>) -> Var {
  Var::from_seq(std::sync::Arc::new(n.into_iter().map(Var::Int).collect()))
}

#[derive(Debug, PartialEq)]
struct Ran {
  outcome: String,
  mesh: Option<Var>,
  fuel: Option<u64>,
}

/// Runs the program; the calls that ran flat, and those refused.
fn run(text: &str, depth: usize, flat: bool, budget: Option<Budget>) -> (Ran, (u64, u64)) {
  let mut way = Way::new(mesh(text, depth), flat).unwrap_or_else(|e| panic!("{e}\n{text}"));
  let ran = way.run(budget);
  (ran, way.mesh.flat_calls())
}

/// A program ready to run, again and again, its calls one way or the other.
struct Way {
  mesh: Mesh,
  wire: Arc<CompiledWire>,
  /// Its instructions one by one, each paid for by itself.
  literal: bool,
}

impl Way {
  fn new(mut mesh: Mesh, flat: bool) -> Result<Way, String> {
    mesh.set_flat_calls(flat);
    let wire = mesh
      .compile("main", otter_core::Type::none())
      .map_err(|e| format!("{e:?}"))?;
    Ok(Way {
      mesh,
      wire,
      literal: false,
    })
  }

  fn run(&mut self, budget: Option<Budget>) -> Ran {
    Mesh::set_literal_code(self.literal);
    let mesh = &mut self.mesh;
    mesh.set_var("m", Var::Int(0));
    mesh.set_var("q", numbers([7, 8, 9]));
    // Twice: a site's second call finds what its first one kept.
    let mut outcome = String::new();
    let running = budget.map(|b| b.start());
    for _ in 0..2 {
      let id = mesh.spawn(&self.wire, Var::None).expect("spawns");
      match &running {
        None => mesh.tick(),
        Some(running) => mesh.tick_budgeted(running),
      };
      outcome += &match mesh.take_outcome(id) {
        Some(Outcome::Completed(v)) => format!("{v:?};"),
        Some(other) => format!("{other:?};"),
        None => panic!("did not finish"),
      };
    }
    Mesh::set_literal_code(false);
    Ran {
      outcome,
      mesh: mesh.get_var("m"),
      fuel: running.map(|r| r.fuel_used()),
    }
  }
}

fn seeds() -> std::ops::Range<u64> {
  match std::env::var("FLAT_SEEDS") {
    Ok(range) => {
      let (from, to) = range.split_once("..").expect("FROM..TO");
      from.parse().expect("a number")..to.parse().expect("a number")
    }
    Err(_) if cfg!(miri) => 0..4,
    Err(_) => 0..if cfg!(debug_assertions) { 600 } else { 6000 },
  }
}

/// What a run over many seeds saw.
#[derive(Default)]
struct Seen {
  flat: u64,
  refused: u64,
  failed: u64,
  cut: u64,
  invalid: u64,
  /// Programs that also ran without a budget; the others are too long.
  plain: u64,
}

fn fuel(units: u64) -> Option<Budget> {
  Some(Budget {
    fuel: Some(units),
    ..Default::default()
  })
}

/// Programs whose loops multiply their calls stop here, on both alike.
const WHOLE: u64 = 100_000;

fn compare(seed: u64, seen: &mut Seen) {
  let text = generate(seed, false);
  let Ok(program) = load(&text) else {
    panic!("seed {seed} does not load: {:?}\n{text}", load(&text).err());
  };
  // Sometimes a limit the program runs into.
  let depth = if seed.is_multiple_of(5) { 3 } else { 64 };
  // Calls on the flat stack, on frames, and one of the two at a time with
  // the instructions one by one.
  let ways = [true, false, seed.is_multiple_of(2)];
  let mut ways = ways.map(|flat| Way::new(mesh_of(&program, depth), flat));
  let [Ok(flat), Ok(frames), Ok(literal)] = &mut ways else {
    if std::env::var_os("FLAT_WHY").is_some() {
      println!("seed {seed}: {:?}", ways[0].as_ref().err());
    }
    // A type compose works out and the generator did not.
    seen.invalid += 1;
    return;
  };
  literal.literal = true;
  let a = flat.run(fuel(WHOLE));
  let b = frames.run(fuel(WHOLE));
  assert_eq!(a, b, "seed {seed}, metered\n{text}");
  assert_eq!(a, literal.run(fuel(WHOLE)), "seed {seed}, literal\n{text}");
  seen.failed += u64::from(a.outcome.contains("Failed"));
  let spent = a.fuel.expect("metered");
  if spent < WHOLE {
    seen.plain += 1;
    let (plain, other) = (flat.run(None), frames.run(None));
    assert_eq!(plain, other, "seed {seed}\n{text}");
    assert_eq!(
      (&plain.outcome, &plain.mesh),
      (&a.outcome, &a.mesh),
      "seed {seed}\n{text}"
    );
  }
  // Out of fuel in the middle: at every unit for a short program, at a few
  // for a long one.
  let step = (spent / 12).max(1);
  let cutoffs = (1..spent.min(60)).chain((60..spent).step_by(step as usize));
  // Miri runs a thousandth as fast.
  for cutoff in cutoffs.step_by(if cfg!(miri) { 29 } else { 1 }) {
    let (a, b) = (flat.run(fuel(cutoff)), frames.run(fuel(cutoff)));
    assert_eq!(a, b, "seed {seed}, {cutoff} of {spent} units\n{text}");
    let c = literal.run(fuel(cutoff));
    assert_eq!(
      a, c,
      "seed {seed}, {cutoff} of {spent} units, literal\n{text}"
    );
    seen.cut += 1;
  }
  let taken = flat.mesh.flat_calls();
  assert_eq!(frames.mesh.flat_calls().0, 0, "frames were asked for");
  (seen.flat, seen.refused) = (seen.flat + taken.0, seen.refused + taken.1);
}

#[test]
fn flat_calls_agree_with_frames() {
  let seeds = seeds();
  let next = std::sync::atomic::AtomicU64::new(seeds.start);
  let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(8));
  let work = || {
    let mut seen = Seen::default();
    loop {
      let seed = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
      if seed >= seeds.end {
        return seen;
      }
      if cfg!(miri) {
        // Miri keeps some of the environment it was built in: say what came.
        println!("seed {seed}");
      }
      compare(seed, &mut seen);
    }
  };
  let all: Vec<Seen> = if cfg!(target_family = "wasm") {
    vec![work()]
  } else {
    std::thread::scope(|scope| {
      let running: Vec<_> = (0..threads).map(|_| scope.spawn(work)).collect();
      let ended = running.into_iter().map(|t| t.join().expect("agrees"));
      ended.collect()
    })
  };
  let sum = |of: fn(&Seen) -> u64| all.iter().map(of).sum::<u64>();
  let (flat, refused, failed) = (sum(|s| s.flat), sum(|s| s.refused), sum(|s| s.failed));
  let (cut, invalid) = (sum(|s| s.cut), sum(|s| s.invalid));
  let plain = sum(|s| s.plain);
  println!(
    "seeds {seeds:?}, {plain} of them also without a budget: {flat} calls flat, {refused} refused, {failed} programs failed, {cut} cut short, {invalid} not valid"
  );
  if seeds.end - seeds.start < 100 {
    return; // Too few to say anything about the generator.
  }
  // The generator still makes what this is about.
  assert!(flat > refused, "{flat} flat, {refused} refused");
  assert!(refused > 0 && failed > 0 && cut > 0);
  assert!(invalid * 5 < seeds.end - seeds.start, "{invalid} not valid");
}

/// Every call of a program that qualifies runs flat, with a budget or
/// without one.
#[test]
fn recursion_runs_flat() {
  let text = "@fn(Fib input: Int output: Int params: {} { = n
  n | If({IsLess(2)} {n} { n | Math.Subtract(1) | Fib = a  n | Math.Subtract(2) | Fib | Math.Add(a) }) })
@fn(Main input: None output: Int params: {} { 15 | Fib })";
  for budget in [None, Some(Budget::default())] {
    let (ran, (flat, refused)) = run(text, 64, true, budget);
    assert_eq!(ran.outcome, "Int(610);Int(610);");
    assert!(flat >= 2 && refused == 0, "{flat} flat, {refused} refused");
  }
}

/// Runaway recursion ends at the mesh's limit, on a small native stack,
/// however high the limit is; and the mesh works on afterwards.
#[test]
#[cfg_attr(miri, ignore = "a hundred thousand calls")]
#[cfg(not(target_family = "wasm"))]
fn runaway_recursion_needs_no_native_stack() {
  let run = || {
    let text = "@fn(Down input: Int output: Int params: {s: [Int]} {
  = n
  n | If({IsMore(99990)} {n} { n | Math.Add(1) | Down(s: s) | Math.Subtract(1) })
})
@fn(Forever input: Int output: Int params: {} { Math.Add(1) | Forever | Math.Add(1) })
@fn(Main input: None output: Int params: {} { 0 | Down(s: [1 2 3]) })
@fn(Other input: None output: Int params: {} { 0 | Forever })";
    let mut mesh = mesh(text, 100_000);
    mesh.add_wire(WireDef {
      name: "other".into(),
      looped: false,
      flow: vec![ShardDef::call("Other", vec![])],
    });
    let main = mesh.compile("main", otter_core::Type::none()).unwrap();
    let other = mesh.compile("other", otter_core::Type::none()).unwrap();
    for _ in 0..3 {
      let id = mesh.spawn(&other, Var::None).unwrap();
      mesh.tick();
      let Some(Outcome::Failed(err)) = mesh.take_outcome(id) else {
        panic!("expected the limit");
      };
      let d = err.diagnostic().expect("structured");
      assert_eq!(d.code, "recursion-limit");
      let id = mesh.spawn(&main, Var::None).unwrap();
      mesh.tick();
      match mesh.take_outcome(id) {
        Some(Outcome::Completed(v)) => assert_eq!(v, Var::Int(0)),
        other => panic!("{other:?}"),
      }
    }
    assert_eq!(mesh.flat_calls().1, 0);
  };
  std::thread::Builder::new()
    .stack_size(if cfg!(debug_assertions) {
      1 << 20
    } else {
      256 << 10
    })
    .spawn(run)
    .unwrap()
    .join()
    .unwrap();
}

/// What a call was given and what it made is let go when it ends, however
/// it ends: the host's reference is the only one again, with the mesh alive.
#[test]
fn a_call_lets_go_of_its_values() {
  let text = "@fn(Down input: Int output: Int params: {s: [Int] t: [Int]} {
  = n
  s | Var(own)  n | Push(own)
  // A local of the call that holds what the host gave when it returns.
  t | Var(kept)  n | If({IsMore(3)} {t | Update(kept)})
  // Not what is expected, and let go of at once.
  t | ToAny | ExpectInt(default: 0) = zero
  n | If({IsLessEqual(zero)} {s | Take(kept.0)} { n | Math.Subtract(1) | Down(s: own t: t) | Math.Add(kept.1) | Math.Subtract(1) })
})
@fn(Same input: [Int] output: [Int] params: {n: Int} {
  = s
  n | If({IsLessEqual(0)} {s} { n | Math.Subtract(1) = m  s | Same(n: m) })
})
@fn(Main input: [Int] output: Any params: {} { = s  s | Same(n: 9) = again  6 | Down(s: again t: s) = x  5 | Down(s: s t: s) = y  again | Var(z)  7 | Push(z)  2 | Down(s: z t: s) = w  again })";
  // Fine, an index past the end at the deepest call, and too deep.
  for (first, depth, fails) in [(0, 64, false), (99, 64, true), (0, 8, true)] {
    for flat in [true, false] {
      for budget in [None, Some(Budget::default())] {
        let mut mesh = mesh(text, depth);
        mesh.set_flat_calls(flat);
        let ty = otter_core::Type::seq(otter_core::Type::int());
        let wire = mesh.compile("main", ty).unwrap();
        let given = std::sync::Arc::new(vec![Var::Int(first), Var::Int(1)]);
        for _ in 0..3 {
          let id = mesh.spawn(&wire, Var::from_seq(given.clone())).unwrap();
          match &budget {
            None => mesh.tick(),
            Some(b) => mesh.tick_budgeted(&b.start()),
          };
          let outcome = mesh.take_outcome(id).expect("finished");
          assert_eq!(matches!(outcome, Outcome::Failed(_)), fails, "{outcome:?}");
          drop(outcome);
          assert_eq!(std::sync::Arc::strong_count(&given), 1, "flat: {flat}");
        }
        assert_eq!(*given, [Var::Int(first), Var::Int(1)]);
        assert_eq!(mesh.flat_calls().0 > 0, flat);
      }
    }
  }
}

/// A text read out of a record to be converted or counted is only lent; one
/// put into a record goes there whole. In every way, and when it fails, the
/// host's is the only one left at the end.
#[test]
fn texts_that_are_converted_are_let_go() {
  let body = "= r
  r | Var(own)
  own.s | ToInt = n
  r.s | ToFloat | ToInt | Math.Add(n) = m
  r.s | Count | Math.Add(m) = k
  \"\" | Var(long)  r.s | AppendTo(long)  r.s | AppendTo(long)
  0 | Var(i)
  Repeat({ r.s | ToString = t  {n: own.n s: t} | Update(own)  own.s | Count | Math.Add(i) | Update(i) } times: 3)
  long | Count | Math.Add(k) | Math.Add(i)";
  let text = format!(
    "@fn(F input: {{n: Int s: String}} output: Int params: {{}} {{ {body} }})
@fn(Main input: {{n: Int s: String}} output: Int params: {{}} {{ F }})"
  );
  // 12 twice, two characters, four, and three times two.
  for (held, wanted) in [("12", Some(36)), ("x", None), ("1.5", None)] {
    for flat in [true, false] {
      for budget in [None, Some(Budget::default())] {
        let mut mesh = mesh(&text, 64);
        mesh.set_flat_calls(flat);
        let given: Arc<str> = Arc::from(held);
        let input = Var::table([("n", Var::Int(1)), ("s", Var::from_string(given.clone()))]);
        let wire = mesh.compile("main", input.type_of()).unwrap();
        for _ in 0..3 {
          let id = mesh.spawn(&wire, input.clone()).unwrap();
          match &budget {
            None => mesh.tick(),
            Some(b) => mesh.tick_budgeted(&b.start()),
          };
          match (mesh.take_outcome(id).expect("finished"), wanted) {
            (Outcome::Completed(got), Some(wanted)) => assert_eq!(got, Var::Int(wanted)),
            (Outcome::Failed(_), None) => {}
            (outcome, _) => panic!("{held}: {outcome:?}"),
          }
          assert_eq!(Arc::strong_count(&given), 2, "{held}, flat: {flat}");
        }
      }
    }
  }
}

/// The sum that makes a call's input runs after its other arguments are in
/// place; when it overflows, what was spent is what it is step by step.
#[test]
fn an_input_that_overflows_has_spent_what_it_says() {
  let text = "@fn(Down input: Int output: Int params: {by: Int k: Int} { = n
  n | If({Is(0)} {k} { n | Math.Add(by) | Math.Add(9223372036854775800) | Math.Add(5) | Down(by: k k: by) }) })
@fn(Slide input: Int output: Int params: {by: Int k: Int} { = n
  k | If({Is(0)} {n} { k | Math.Subtract(1) = l  n | Math.Add(1000000000) | Slide(by: by k: l) }) })
@fn(Main input: None output: Int params: {} {
  Maybe({3 | Down(by: 1 k: 2)} {-1} silent: true) = a
  9223372034000000000 | Slide(by: 1 k: 9) | Math.Add(a) })";
  let mut ways = [true, false, true].map(|flat| Way::new(mesh(text, 64), flat).expect("valid"));
  ways[2].literal = true;
  let [a, b, c] = ways.map(|mut way| way.run(Some(Budget::default())));
  assert!(a.outcome.contains("overflow"), "{a:?}");
  assert_eq!(a, b);
  assert_eq!(a, c);
}

/// Calls whose results are only returned: through many callers at once, as
/// numbers and as what has to be released, and failing at the bottom.
#[test]
fn a_result_passes_through_callers_that_only_return_it() {
  let text = "@fn(Even input: Int output: Bool params: {} { = n
  n | If({Is(0)} {true} {n | Math.Subtract(1) | Odd}) })
@fn(Odd input: Int output: Bool params: {} { = n
  n | If({Is(0)} {false} {n | Math.Subtract(1) | Even}) })
@fn(Down input: Int output: Int params: {by: Int k: Int} { = n
  n | If({IsLess(1)} {k | Math.Divide(n)} { k | Math.Add(1) = l  n | Math.Subtract(by) | Down(by: by k: l) }) })
@fn(Pair input: Int output: Any params: {} { = n
  n | If({Is(0)} {[1 2]} { n | Math.Subtract(1) | Pair }) })
@fn(Main input: None output: Any params: {} {
  9 | Even = a  50 | Even = b  7 | Down(by: 2 k: 40) = c  5 | Pair = d
  Maybe({6 | Down(by: 2 k: 0)} {-9} silent: true) = e
  [a b c d e] })";
  for flat in [true, false] {
    let (ran, (entered, refused)) = run(text, 64, flat, None);
    // At -1 after four steps, 44 by -1; at 0 a division by zero.
    let once = "Seq([Bool(false), Bool(true), Int(-44), Seq([Int(1), Int(2)]), Int(-9)]);";
    assert_eq!(ran.outcome, once.repeat(2), "flat: {flat}");
    assert_eq!((entered > 0, refused > 0), (flat, !flat));
  }
}

/// A call reads the mesh variable it was given as it was, whatever it does
/// to the variable itself.
#[test]
fn a_mesh_variable_given_to_a_call_may_change_below_it() {
  let text = "@fn(Change input: Int output: Int params: {s: [Int]} uses: [q] mutates: [q] {
  = n
  n | If({IsLessEqual(0)} {0} {
    [n n n] | Update(q)
    n | Push(q)
    n | Math.Subtract(1) | Change(s: q) = below
    [n] | Update(q)
    s | Take(0) | Math.Add(below)
  })
})
@fn(Main input: None output: Int params: {} uses: [q] mutates: [q] { BEFORE 5 | Change(s: q) })";
  // From the flat stack, and from a frame of the engine, where `Maybe` keeps
  // `Main`.
  for before in ["", "Maybe({none} silent: true)"] {
    let text = text.replace("BEFORE", before);
    for flat in [true, false] {
      let (ran, (entered, _)) = run(&text, 64, flat, None);
      // 7 + 5 + 4 + 3 + 2, then with the [5] the first run left.
      assert_eq!(ran.outcome, "Int(21);Int(19);", "flat: {flat}");
      assert_eq!(entered > 0, flat);
    }
  }
}

/// Shortcuts that hold only for some values, on either side of the line.
#[test]
fn shortcuts_give_what_the_whole_way_gives() {
  let cases = [
    // An entry kept in its place, and read on the way there as well.
    (
      "{a: 1 b: 10} | Var(s)  s.b = q | Math.Add(1) = z  {a: z b: q} | Update(s)  [s.a \",\" s.b]",
      Ok("11,10"),
    ),
    // A text changed in place, more than once.
    (
      "[\"banana\"] | String.Join | String.Replace(\"an\" \"xy\") = t  [t]",
      Ok("bxyxya"),
    ),
    // A text a record would take, but for another reader: the next round, or
    // another name of it.
    (
      "7 | ToString = t  {n: 1 s: \"a\"} | Var(r)  \"\" | Var(all)  Repeat({ {n: r.n s: t} | Update(r)  r.s | AppendTo(all) } times: 4)  [all]",
      Ok("7777"),
    ),
    (
      "{n: 1 s: \"a\"} | Var(r)  7 | ToString = t = u  {n: r.n s: t} | Update(r)  [u \",\" r.s]",
      Ok("7,7"),
    ),
    // A number that comes from an addition one way and not the other.
    (
      "[5 6] = xs  0 | Var(i)  0 | Var(s)  Repeat({ i | Math.Mod(2) | If({Is(0)} {xs.1} {i | Math.Add(100)}) | Math.Add(1) | Math.Add(s) | Update(s)  Math.Inc(i) } times: 4)  [s]",
      Ok("220"),
    ),
    ("-9.0e15 | ToInt = n  [n]", Ok("-9000000000000000")),
    (
      "1.0e9 | Var(x)  x | Math.Multiply(x) | ToInt = n  [n]",
      Ok("1000000000000000000"),
    ),
    (
      "1.0e10 | Var(x)  x | Math.Multiply(x) | ToInt = n  [n]",
      Err("not representable"),
    ),
    (
      "0.0 | Var(x)  x | Math.Divide(x) | ToInt = n  [n]",
      Err("not representable"),
    ),
  ];
  for (body, wanted) in cases {
    let text = format!(
      "@fn(F input: Int output: String params: {{}} {{ {body} | String.Format }})
@fn(Main input: None output: String params: {{}} {{ 1 | F }})"
    );
    for flat in [true, false] {
      let mut mesh = mesh(&text, 64);
      mesh.set_flat_calls(flat);
      let wire = mesh.compile("main", otter_core::Type::none()).unwrap();
      let id = mesh.spawn(&wire, Var::None).unwrap();
      mesh.tick();
      match (mesh.take_outcome(id).expect("finished"), wanted) {
        (Outcome::Completed(got), Ok(wanted)) => assert_eq!(got, Var::string(wanted), "{body}"),
        (Outcome::Failed(err), Err(why)) => assert!(err.to_string().contains(why), "{err}"),
        (outcome, _) => panic!("{body}: {outcome:?}"),
      }
    }
  }
}

/// What a reload to `text` installs, without its wires.
fn revision(mesh: &Mesh, text: &str) -> Mesh {
  let mut next = mesh.revision();
  for f in &load(text).unwrap().lowered.functions {
    next.add_function(f.clone());
  }
  next
}

/// Takes a reload to `text`, whose wire is the same.
fn reload(mesh: &mut Mesh, text: &str) {
  let mut next = revision(mesh, text);
  next.add_wire(main_wire());
  next.compile("main", otter_core::Type::none()).unwrap();
  mesh.install_revision(next, &Default::default());
}

fn completed(mesh: &mut Mesh, id: otter_core::InstanceId) -> Var {
  match mesh.take_outcome(id) {
    Some(Outcome::Completed(got)) => got,
    other => panic!("did not finish: {other:?}"),
  }
}

/// `Between` is the same body before and after a reload of what it calls,
/// so nothing but the reload itself says that its code here is old. `Top`
/// and all that calls it change: nothing but the image could still hold it.
#[test]
fn after_a_reload_calls_reach_the_new_body_and_the_old_ends() {
  let program = |by: i64| {
    format!(
      "@fn(End input: Int output: Int params: {{}} {{ = n
  n | If({{IsLessEqual(0)}} {{{by}}} {{ n | Math.Subtract(1) | End }}) }})
@fn(Between input: Int output: Int params: {{}} {{ = n
  n | If({{IsLessEqual(0)}} {{2 | End}} {{ n | Math.Subtract(1) | Between }}) }})
@fn(Top input: Int output: Int params: {{}} {{ = n
  n | If({{IsLessEqual(0)}} {{3 | Between | Math.Add({by})}} {{ n | Math.Subtract(1) | Top }}) }})
@fn(Main input: None output: Int params: {{}} {{ {by} | Math.Min(1) | Top }})"
    )
  };
  for flat in [true, false] {
    let mut mesh = mesh(&program(1), 64);
    mesh.set_flat_calls(flat);
    let mut old: Option<std::sync::Weak<_>> = None;
    for by in [1, 10, 100] {
      if by > 1 {
        reload(&mut mesh, &program(by));
        let old = old.as_ref().and_then(|body| body.upgrade());
        assert!(old.is_none(), "{by}: the old body is still held");
      }
      let wire = mesh.compile("main", otter_core::Type::none()).unwrap();
      old = wire.function_body("Top");
      assert!(old.is_some());
      // Twice: the second finds what the first one kept.
      for _ in 0..2 {
        let id = mesh.spawn(&wire, Var::None).unwrap();
        mesh.tick();
        assert_eq!(completed(&mut mesh, id), Var::Int(2 * by), "flat: {flat}");
      }
      assert_eq!(mesh.flat_calls().0 > 0, flat);
    }
  }
}

/// A looping instance keeps its call sites across a reload, and with them
/// where each found its body.
#[test]
fn a_site_that_lives_through_a_reload_looks_again() {
  let program = |by: i64| {
    format!(
      "@fn(End input: Int output: Int params: {{}} {{ = n
  n | If({{IsLessEqual(0)}} {{{by}}} {{ n | Math.Subtract(1) | End }}) }})
@fn(Again input: Int output: Int params: {{}} mutates: [m] {{ = n
  n | If({{IsLessEqual(0)}} {{2 | End | Update(m)}} {{ n | Math.Subtract(1) | Again }}) }})
@fn(Loop input: None output: Int params: {{}} mutates: [m] {{ 1 | Again }})
@fn(Main input: None output: Int params: {{}} {{ 0 }})"
    )
  };
  let looping = || WireDef {
    name: "looping".into(),
    looped: true,
    flow: vec![ShardDef::call("Loop", vec![])],
  };
  for flat in [true, false] {
    let mut mesh = mesh(&program(1), 64);
    mesh.set_flat_calls(flat);
    mesh.add_wire(looping());
    let wire = mesh.compile("looping", otter_core::Type::none()).unwrap();
    mesh.spawn(&wire, Var::None).unwrap();
    for by in [1, 10, 100] {
      if by > 1 {
        let mut next = revision(&mesh, &program(by));
        next.add_wire(looping());
        next.compile("looping", otter_core::Type::none()).unwrap();
        mesh.install_revision(next, &Default::default());
      }
      for _ in 0..3 {
        mesh.set_var("m", Var::Int(0));
        mesh.tick();
        assert_eq!(mesh.get_var("m"), Some(Var::Int(by)), "flat: {flat}");
      }
    }
    assert_eq!(mesh.flat_calls().0 > 0, flat);
  }
}

/// A group in flight when reloads come finishes on the bodies and the table
/// it was entered with; what is outside it is the newest.
#[test]
fn a_group_entered_before_a_reload_ends_as_it_began() {
  let program = |by: i64, group: &str| {
    format!(
      "@fn(Out input: Int output: Int params: {{}} {{ = n
  n | If({{IsLessEqual(0)}} {{{by}}} {{ n | Math.Subtract(1) | Out }}) }})
@fn(P input: Int output: Int params: {{}} {{ = n
  n | If({{IsLessEqual(0)}} {{1 | Out}} {{ n | Math.Subtract(1) | F }}) }})
@fn(F input: Int output: Int params: {{}} {{ = n {group} }})
@fn(Main input: None output: Int params: {{}} {{ 2 | P }})"
    )
  };
  let mut outcomes = Vec::new();
  for flat in [true, false] {
    let waits = "n | When({IsMore(0)} {Pause})  n | P = a  n | Out | Math.Add(a)";
    let mut mesh = mesh(&program(1, waits), 64);
    mesh.set_flat_calls(flat);
    let wire = mesh.compile("main", otter_core::Type::none()).unwrap();
    let id = mesh.spawn(&wire, Var::None).unwrap();
    mesh.tick();
    for by in [10, 100] {
      assert!(mesh.take_outcome(id).is_none(), "still waits");
      reload(&mut mesh, &program(by, "n | P | Math.Add(5000)"));
    }
    mesh.tick();
    outcomes.push(completed(&mut mesh, id));
    // One started now runs the new group.
    let new = mesh.compile("main", otter_core::Type::none()).unwrap();
    let id = mesh.spawn(&new, Var::None).unwrap();
    mesh.tick();
    assert_eq!(completed(&mut mesh, id), Var::Int(10_100), "flat: {flat}");
  }
  // The old `F` of 1, of 0 below it, and `P`: each calls the newest `Out`.
  assert_eq!(outcomes, [Var::Int(300), Var::Int(300)]);
}

/// A compiled wire runs on meshes that did not compile it, which learn the
/// bodies its recursive calls look up when they spawn it: a fresh one for
/// each run, several on several threads, one that knows another program's
/// functions, and after a reload.
#[test]
fn a_wire_recurses_on_meshes_that_did_not_compile_it() {
  let program = |by: i64| {
    format!(
      "@fn(Sum input: Int output: Int params: {{}} {{ = n
  n | If({{IsLessEqual(0)}} {{{by}}} {{ n | Math.Subtract(1) | Sum | Math.Add(n) }}) }})
@fn(Even input: Int output: Bool params: {{}} {{ = n
  n | If({{Is(0)}} {{true}} {{n | Math.Subtract(1) | Odd}}) }})
@fn(Odd input: Int output: Bool params: {{}} {{ = n
  n | If({{Is(0)}} {{false}} {{n | Math.Subtract(1) | Even}}) }})
@fn(Waits input: Int output: Int params: {{}} {{ = n
  n | If({{IsLessEqual(0)}} {{Pause 0}} {{ n | Math.Subtract(1) | Waits | Math.Add(2) }}) }})
@fn(Main input: None output: Any params: {{}} {{ 4 | Sum = a  7 | Even = b  3 | Waits = c  [a b c] }})"
    )
  };
  let wanted = |by: i64| Var::seq(vec![Var::Int(10 + by), Var::Bool(false), Var::Int(6)]);
  let mut home = mesh(&program(0), 64);
  let wire = home.compile("main", otter_core::Type::none()).unwrap();
  let run = |mesh: &mut Mesh, wire: &Arc<CompiledWire>| {
    let id = mesh.spawn(wire, Var::None).unwrap();
    assert_eq!(mesh.run(4), 1);
    completed(mesh, id)
  };
  for flat in [true, false] {
    let mut fresh = mesh(&program(0), 64);
    fresh.set_flat_calls(flat);
    for _ in 0..2 {
      assert_eq!(run(&mut fresh, &wire), wanted(0), "flat: {flat}");
    }
    assert_eq!(fresh.flat_calls().0 > 0, flat);
  }
  // A mesh that knows more than the wire brings.
  let mut other = mesh(
    &format!(
      "{}\n@fn(Down input: Int output: Int params: {{}} {{ = n
  n | If({{IsLessEqual(0)}} {{5}} {{ n | Math.Subtract(1) | Down }}) }})",
      program(0)
    ),
    64,
  );
  other.add_wire(WireDef {
    name: "down".into(),
    looped: false,
    flow: vec![ShardDef::call("Down", vec![])],
  });
  let down = other.compile("down", otter_core::Type::int()).unwrap();
  let waiting = other.spawn(&down, Var::Int(3)).unwrap();
  let id = other.spawn(&wire, Var::None).unwrap();
  other.run(4);
  assert_eq!(completed(&mut other, waiting), Var::Int(5));
  assert_eq!(completed(&mut other, id), wanted(0));
  // On threads of their own; a wasm host has none.
  if !cfg!(target_family = "wasm") {
    std::thread::scope(|scope| {
      for _ in 0..4 {
        scope.spawn(|| {
          for _ in 0..if cfg!(miri) { 1 } else { 20 } {
            assert_eq!(run(&mut mesh(&program(0), 64), &wire), wanted(0));
          }
        });
      }
    });
  }
  // A mesh whose functions were edited refuses the old wire and runs the new,
  // also when that was compiled elsewhere.
  let mut edited = mesh(&program(0), 64);
  assert_eq!(run(&mut edited, &wire), wanted(0));
  let mid = edited.spawn(&wire, Var::None).unwrap();
  edited.tick();
  reload(&mut edited, &program(100));
  assert!(edited.spawn(&wire, Var::None).is_err());
  let mut elsewhere = mesh(&program(100), 64);
  let new = elsewhere.compile("main", otter_core::Type::none()).unwrap();
  assert_eq!(run(&mut edited, &new), wanted(100));
  // What was under way ends as it began.
  assert_eq!(completed(&mut edited, mid), wanted(0));
}
