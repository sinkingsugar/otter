//! Runs one exported function of a module twice in wasmi and times each run,
//! as the scripts time themselves. Loading and translating are not in it.
//!
//! Usage: bench-wasmi PROGRAMS.wasm FUNCTION

use wasmi::{Engine, Linker, Module, Store};

fn main() -> Result<(), Box<dyn std::error::Error>> {
  let mut args = std::env::args().skip(1);
  let (Some(file), Some(function)) = (args.next(), args.next()) else {
    return Err("usage: bench-wasmi PROGRAMS.wasm FUNCTION".into());
  };
  let engine = Engine::default();
  let module = Module::new(&engine, &std::fs::read(file)?[..])?;
  let mut store = Store::new(&engine, ());
  let instance = Linker::new(&engine).instantiate_and_start(&mut store, &module)?;
  let run = instance.get_typed_func::<(), i64>(&store, &function)?;
  for _ in 0..2 {
    let start = std::time::Instant::now();
    let result = run.call(&mut store, ())?;
    let elapsed = start.elapsed().as_secs_f64();
    println!("Result: {result}\nTime: {elapsed:.9}s");
  }
  Ok(())
}
