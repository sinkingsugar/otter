//! Runs a `bench/external` program with and without a fuel budget that it
//! does not reach (docs/runtime-recovery.md, R7): the program prints its
//! own times. `bench_budget FILE [plain|budget]`.
use otter_core::*;
use otter_lang::{MemoryFiles, Program, Source};

fn main() {
  let mut args = std::env::args().skip(1);
  let path = args.next().expect("a script");
  let budget = args.next().as_deref() == Some("budget");
  let text = std::fs::read_to_string(&path).expect("readable");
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
    flow: vec![
      ShardDef::call("RunSingle", vec![]),
      ShardDef::call("RunSingle", vec![]),
    ],
  });
  let wire = mesh
    .compile("bench-main", Type::none())
    .unwrap_or_else(|e| panic!("{e}"));
  let id = mesh.spawn(&wire, Var::None).expect("spawns");
  let running = Budget {
    fuel: Some(1 << 60),
    ..Default::default()
  }
  .start();
  while mesh.outcome(id).is_none() {
    if budget {
      mesh.tick_budgeted(&running);
    } else {
      mesh.tick();
    }
  }
  match mesh.take_outcome(id) {
    Some(Outcome::Completed(_)) => println!("fuel: {}", running.fuel_used()),
    other => panic!("{other:?}"),
  }
}
