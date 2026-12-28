//! Prints the VM instructions of a script's functions:
//! `cargo run --release -p otter-lang --example dump_code -- FILE FUNCTION...`
use otter_core::*;
use otter_lang::{MemoryFiles, Program, Source};

fn main() {
  let mut args = std::env::args().skip(1);
  let path = args.next().expect("a script");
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
  for name in args {
    let ty = program
      .lowered
      .functions
      .iter()
      .find(|f| f.name == name)
      .expect("a function")
      .input;
    mesh.add_wire(WireDef {
      name: format!("dump-{name}"),
      looped: false,
      flow: vec![ShardDef::call(&name, vec![])],
    });
    let wire = mesh.compile(&format!("dump-{name}"), ty).expect("composes");
    for (function, code) in wire.function_instructions() {
      // Whatever it calls as composed with it, or only itself.
      if std::env::var_os("ALL").is_some() || function == name {
        println!("{function}\n  {}", code.join("\n  "));
      }
    }
  }
}
