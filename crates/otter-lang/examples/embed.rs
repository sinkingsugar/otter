//! The smallest host: compiles a script and runs it (README.md).
//!
//! Usage: cargo run --release -p otter-lang --example embed

use otter_core::{Catalog, shards};
use otter_lang::{Program, Source, render};

fn main() {
  // What a script may use is what the host puts in the catalog.
  let catalog = Catalog::new(&[shards::CATALOG]).expect("no shard is there twice");
  let script = Source::new("greet.otr", r#"["Hello, " @name] | String.Join | Log"#);
  let given = [("name".into(), "Ada".into())].into();
  match Program::load(script, &catalog, &given) {
    Ok(program) => {
      let report = program.run().expect("starts");
      assert!(report.succeeded());
    }
    // Nothing has run yet: every problem, with its place.
    Err((script, problems)) => {
      for problem in problems {
        eprint!("{}", render(&problem, &script));
      }
    }
  }
}
