//! Runs a `bench/external` program without limits, with a fuel budget it does
//! not reach, and with a value limit too (docs/run-limits.md §4), and says how
//! long its second run took. Its own report, which is logged, is left out.
//! `bench_budget FILE [plain|budget|values]`.
use otter_core::*;
use otter_lang::{MemoryFiles, Program, Source};

fn main() {
  let mut args = std::env::args().skip(1);
  let path = args.next().expect("a script");
  let limits = args.next().unwrap_or_default();
  let text = std::fs::read_to_string(&path)
    .expect("readable")
    .replace(" | Log", "");
  let catalog = Catalog::new(&[shards::CATALOG]).expect("catalog");
  let program = Program::load_with(
    Source::new(&path, &text),
    &catalog,
    &Default::default(),
    &MemoryFiles::default(),
  )
  .map_err(|(_, d)| format!("{d:?}"))
  .expect("loads");
  let mut mesh = Mesh::new();
  for f in &program.lowered.functions {
    mesh.add_function(f.clone());
  }
  mesh.add_wire(WireDef {
    name: "bench-main".into(),
    looped: false,
    flow: vec![ShardDef::call("RunSingle", vec![])],
  });
  let wire = mesh
    .compile("bench-main", Type::none())
    .unwrap_or_else(|e| panic!("{e}"));
  let mut running = Budget {
    fuel: Some(1 << 60),
    ..Default::default()
  }
  .start();
  if limits == "values" {
    running = running.limit_values(1 << 30);
  }
  let mut last = 0.0;
  for _ in 0..2 {
    let id = mesh.spawn(&wire, Var::None).expect("spawns");
    let started = std::time::Instant::now();
    while mesh.outcome(id).is_none() {
      if matches!(limits.as_str(), "budget" | "values") {
        mesh.tick_budgeted(&running);
      } else {
        mesh.tick();
      }
    }
    last = started.elapsed().as_secs_f64();
    match mesh.take_outcome(id) {
      Some(Outcome::Completed(_)) => {}
      other => panic!("{other:?}"),
    }
  }
  println!("{:.4} ms, fuel {}", last * 1e3, running.fuel_used());
}
