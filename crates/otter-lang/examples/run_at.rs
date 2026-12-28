//! `otter run FILE` for `bench/external/variants.py`, with one more shard:
//! `Bench.At` reads a table's entry by its place in key order, as a host does
//! and no core shard can.
//!
//! Usage: cargo run --release -p otter-lang --example run_at -- run FILE

use otter_core::args::Args;
use otter_core::compose::ComposeCtx;
use otter_core::describe::{
  Forms, InputDesc, OutputDesc, ParamDecl, Params, Requirement, ShardDesc, Targets, TypeName,
};
use otter_core::instance::{InstanceCtx, LeafCtx};
use otter_core::shards::Operand;
use otter_core::shards::leaf::{LeafShard, leaf_type};
use otter_core::signature::{Effects, Lifetime};
use otter_core::{Catalog, Composed, Error, Flow, Result, ShardType, Type, Var};
use otter_lang::{Program, Source, render};

const AT: ShardDesc = ShardDesc {
  name: "Bench.At",
  version: 1,
  summary: "The value at a place of a table's key order, plus the length of its key.",
  help: "",
  params: Params::Declared(&[ParamDecl::new(
    "percent",
    "Where: 0 is the first entry, 100 the last.",
    Forms::LITERAL,
    &[TypeName::Int],
    Requirement::Required,
  )]),
  input: InputDesc::Types(&[TypeName::Table]),
  output: OutputDesc::Fixed(TypeName::Int),
  targets: Targets::All,
  aliases: &[],
  effects: Effects::NONE,
  lifetime: Lifetime::Stateless,
};

struct At;

impl LeafShard for At {
  type Compiled = Operand;
  type State = ();
  const DESC: ShardDesc = AT;

  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<Operand>> {
    Ok(Composed {
      compiled: Operand::compose_arg(args, "percent", AT.name, ctx)?.0,
      output: Type::int(),
    })
  }

  fn instantiate(_: &Operand, _: &mut InstanceCtx) -> Result<()> {
    Ok(())
  }

  fn activate(percent: &Operand, _: &mut (), ctx: &mut impl LeafCtx, input: &Var) -> Result<Flow> {
    let (Var::Table(table), Var::Int(percent)) = (input, percent.get(ctx)) else {
      return Err(Error::Activation("Bench.At: not a table".into()));
    };
    let place = table.len().saturating_sub(1) * percent as usize / 100;
    match (table.key_at(place), table.slot(place)) {
      (Some(key), Some(Var::Int(n))) => Ok(Flow::Next(Var::Int(n + key.len() as i64))),
      _ => Err(Error::Activation("Bench.At: no such Int".into())),
    }
  }
}

static AT_TYPE: ShardType = leaf_type::<At>();

fn main() {
  let mut args = std::env::args().skip(1);
  let (Some("run"), Some(file)) = (args.next().as_deref(), args.next()) else {
    panic!("usage: run_at run FILE");
  };
  let catalog = Catalog::new(&[otter_core::shards::CATALOG, &[&AT_TYPE]]).expect("no duplicates");
  let text = std::fs::read_to_string(&file).expect("the file");
  let source = Source::new(file, text);
  let program = match Program::load(source, &catalog, &Default::default()) {
    Ok(program) => program,
    Err((source, diagnostics)) => {
      diagnostics
        .iter()
        .for_each(|d| eprint!("{}", render(d, &source)));
      std::process::exit(1);
    }
  };
  let report = program.run();
  if !report.as_ref().is_ok_and(|r| r.succeeded()) {
    eprintln!("error: {:?}", report.map(|r| format!("{:?}", r.outcomes)));
    std::process::exit(1);
  }
}
