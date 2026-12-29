//! Shards that cannot suspend.
//!
//! "Leaf" means the shard never suspends, not that it does little work. An
//! I/O wrapper qualifies only if it returns without blocking; one that waits
//! on I/O is an async shard ([`crate::shards::async_shard`]).
//!
//! [`Leaf`] adapts a [`LeafShard`] to the shard contract ([`Shard`]): its
//! [`Flow`] result becomes a [`Step`] at the boundary, after the output
//! check.

use crate::args::Args;
use std::marker::PhantomData;

use super::*;
use crate::describe::ShardDesc;
use crate::instance::{CleanupCtx, InstanceCtx, LeafCtx};
use crate::shard::{ActivationCtx, Flow, Shard, Step};

/// A shard that cannot suspend. Prototype API.
pub trait LeafShard: 'static {
  type Compiled: Send + Sync + 'static;
  type State: 'static;

  /// The shard's description: identity, documentation and parameters. The
  /// shared decoder enforces the declared parameters.
  const DESC: ShardDesc;

  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<Self::Compiled>>;

  fn instantiate(compiled: &Self::Compiled, ctx: &mut InstanceCtx) -> Result<Self::State>;

  /// Must not block. Can stop, restart or return, but not suspend.
  fn activate(
    compiled: &Self::Compiled,
    state: &mut Self::State,
    ctx: &mut impl LeafCtx,
    input: &Var,
  ) -> Result<Flow>;

  /// `activate`, on an input nothing reads afterwards: it may be changed
  /// into the output, or left as anything.
  fn activate_owned(
    compiled: &Self::Compiled,
    state: &mut Self::State,
    ctx: &mut impl LeafCtx,
    input: &mut Var,
  ) -> Result<Flow> {
    Self::activate(compiled, state, ctx, input)
  }

  fn cleanup(_compiled: &Self::Compiled, _state: &mut Self::State, _ctx: &mut CleanupCtx) {}
}

/// Adapts a [`LeafShard`] to the shard contract.
pub struct Leaf<L>(PhantomData<fn() -> L>);

/// The shard type of a leaf shard.
pub const fn leaf_type<L: LeafShard>() -> ShardType {
  ShardType::new(L::DESC).implemented_by::<Leaf<L>>()
}

/// A leaf or async shard's compose output with the type compose declared
/// for it, so produced values can be checked against it
/// ([`check_output`]).
pub struct Checked<C> {
  pub(crate) inner: C,
  pub(crate) output: Type,
}

/// Whether produced values are checked against their compose output type:
/// always in debug builds, in release with the `output-checks` feature.
pub(crate) const OUTPUT_CHECKS: bool = cfg!(any(debug_assertions, feature = "output-checks"));

/// Fails when a shard produced a value its own compose output type does not
/// admit (a bug in the shard: it drifted from its declared type). Checked on
/// the value, without interning its type.
pub(crate) fn check_output(name: &str, output: Type, value: &Var) -> Result<()> {
  if !OUTPUT_CHECKS || output.admits(value) {
    return Ok(());
  }
  let mut text = value.to_string();
  if text.len() > 120 {
    let mut cut = 120;
    while !text.is_char_boundary(cut) {
      cut -= 1;
    }
    text.truncate(cut);
    text.push_str("...");
  }
  Err(Error::Activation(format!(
    "{name} produced {text}, which its declared output type {output} does not admit (a bug in the shard)"
  )))
}

pub(crate) fn checked<C>(composed: Composed<C>) -> Composed<Checked<C>> {
  Composed {
    output: composed.output,
    compiled: Checked {
      inner: composed.compiled,
      output: composed.output,
    },
  }
}

impl<L: LeafShard> Shard for Leaf<L> {
  type Compiled = Checked<L::Compiled>;
  type State = L::State;
  const NAME: &'static str = L::DESC.name;
  const VERSION: u32 = L::DESC.version;

  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<Checked<L::Compiled>>> {
    L::compose(args, ctx).map(checked)
  }

  fn instantiate(c: &Checked<L::Compiled>, ctx: &mut InstanceCtx) -> Result<L::State> {
    L::instantiate(&c.inner, ctx)
  }

  fn inline(c: &Checked<L::Compiled>) -> Option<crate::inline::InlineOp> {
    crate::inline::leaf::<L>(&c.inner)
  }

  fn vm_leaf(c: &Checked<L::Compiled>) -> Option<crate::inline::LeafForm<'_>> {
    crate::inline::LeafForm::of::<L>(&c.inner)
  }

  fn activate(
    c: &Checked<L::Compiled>,
    s: &mut L::State,
    ctx: &mut ActivationCtx<'_>,
    input: &Var,
  ) -> Result<Step> {
    Ok(match L::activate(&c.inner, s, ctx, input)? {
      Flow::Next(v) => {
        check_output(L::DESC.name, c.output, &v)?;
        Step::Next(v)
      }
      Flow::Stop => Step::Stop,
      Flow::Restart => Step::Restart,
      Flow::Return(v) => Step::Return(v),
    })
  }

  fn cleanup(c: &Checked<L::Compiled>, s: &mut L::State, ctx: &mut CleanupCtx) {
    L::cleanup(&c.inner, s, ctx)
  }
}

macro_rules! no_state {
  ($compiled:ty) => {
    type State = ();
    fn instantiate(_: &$compiled, _: &mut InstanceCtx) -> Result<()> {
      Ok(())
    }
  };
}

pub struct Const;

impl LeafShard for Const {
  type Compiled = Var;
  no_state!(Var);
  const DESC: ShardDesc = CONST_DESC;

  fn compose(args: &Args, _: &mut ComposeCtx<'_>) -> Result<Composed<Var>> {
    compose_const(args)
  }

  fn activate(value: &Var, _: &mut (), _: &mut impl LeafCtx, _: &Var) -> Result<Flow> {
    Ok(Flow::Next(value.clone()))
  }
}

/// `Var`: declares a mutable local holding the input.
pub struct VarDecl;

impl LeafShard for VarDecl {
  type Compiled = Binding;
  no_state!(Binding);
  const DESC: ShardDesc = VAR_DESC;

  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<Binding>> {
    compose_var(args, ctx)
  }

  fn activate(b: &Binding, _: &mut (), ctx: &mut impl LeafCtx, input: &Var) -> Result<Flow> {
    ctx.set(*b, input.clone());
    Ok(Flow::Next(input.clone()))
  }
}

/// `= name`: declares an immutable local holding the input.
pub struct Bind;

impl LeafShard for Bind {
  type Compiled = Binding;
  no_state!(Binding);
  const DESC: ShardDesc = BIND_DESC;

  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<Binding>> {
    compose_bind(args, ctx)
  }

  fn activate(b: &Binding, _: &mut (), ctx: &mut impl LeafCtx, input: &Var) -> Result<Flow> {
    ctx.set(*b, input.clone());
    Ok(Flow::Next(input.clone()))
  }
}

/// `Keep`: persistent state, initialized the first time the instance
/// reaches it.
pub struct Keep;

impl LeafShard for Keep {
  type Compiled = ();
  no_state!(());
  const DESC: ShardDesc = KEEP_DESC;

  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<()>> {
    compose_keep(args, ctx)
  }

  /// The slot already holds its value (set when the frame was created, or
  /// carried over by a reload): nothing to do but pass the input on.
  fn activate(_: &(), _: &mut (), _: &mut impl LeafCtx, input: &Var) -> Result<Flow> {
    Ok(Flow::Next(input.clone()))
  }
}

/// Assigns the input to an existing mutable variable, or to a key of the
/// table it holds.
pub struct Update;

pub enum UpdateCode {
  Whole(Binding),
  /// A key of a fixed table, by its place in key order.
  Slot(Binding, usize),
  Key(Box<(Binding, Operand)>),
}

impl LeafShard for Update {
  type Compiled = UpdateCode;
  no_state!(UpdateCode);
  const DESC: ShardDesc = UPDATE_DESC;

  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<UpdateCode>> {
    compose_update(args, ctx)
  }

  fn activate(code: &UpdateCode, _: &mut (), ctx: &mut impl LeafCtx, input: &Var) -> Result<Flow> {
    let (binding, key) = match code {
      UpdateCode::Whole(b) => {
        ctx.set(*b, input.clone());
        return Ok(Flow::Next(input.clone()));
      }
      UpdateCode::Slot(b, slot) => (*b, Var::Int(*slot as i64)),
      UpdateCode::Key(at) => (at.0, at.1.get(ctx)),
    };
    let mut table = ctx.get(binding);
    ctx.set(binding, Var::None);
    let set = data::set_entry(&mut table, &key, input, ctx.meter());
    ctx.set(binding, table);
    set?;
    Ok(Flow::Next(input.clone()))
  }
}

pub struct Get;

/// A `Get`: a plain read, which the VM runs as an instruction, or a read
/// with a default (and maybe a table key), an ordinary activation.
pub enum GetCode {
  Plain(Binding),
  Default {
    binding: Binding,
    key: Option<Operand>,
    default: Operand,
    /// The default's type: a value it admits is output, else the default.
    accept: Type,
  },
}

impl LeafShard for Get {
  type Compiled = GetCode;
  no_state!(GetCode);
  const DESC: ShardDesc = GET_DESC;

  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<GetCode>> {
    compose_get(args, ctx)
  }

  fn activate(code: &GetCode, _: &mut (), ctx: &mut impl LeafCtx, _: &Var) -> Result<Flow> {
    match code {
      GetCode::Plain(b) => Ok(Flow::Next(ctx.get(*b))),
      GetCode::Default {
        binding,
        key,
        default,
        accept,
      } => {
        let value = ctx.get(*binding);
        if let Some(meter) = ctx.meter() {
          meter_default(meter, &value, key.as_ref().map(|key| key.get(ctx)))?;
        }
        let value = match key {
          None => Some(value),
          Some(key) => match (&value, &key.get(ctx)) {
            (Var::Table(table), Var::String(k)) => table.get(k).cloned(),
            _ => None,
          },
        };
        Ok(Flow::Next(match value {
          Some(v) if accept.admits(&v) => v,
          _ => default.get(ctx),
        }))
      }
    }
  }
}

/// What a `Get` with a default reads: the key, and the value, all of which its
/// type may have to look at.
#[cold]
fn meter_default(meter: &crate::compose_time::Meter, value: &Var, key: Option<Var>) -> Result<()> {
  if !meter.sizes() {
    return Ok(());
  }
  let value = match (value, &key) {
    (value, None) => Some(value),
    (Var::Table(table), Some(Var::String(k))) => {
      meter.read(k.len())?;
      table.get(k)
    }
    _ => None,
  };
  value.map_or(Ok(()), |value| meter.traverse(value).map(|_| ()))
}

/// Increments an Int variable and outputs the new value.
pub struct Inc;

impl LeafShard for Inc {
  type Compiled = Binding;
  no_state!(Binding);
  const DESC: ShardDesc = INC_DESC;

  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<Binding>> {
    compose_inc(args, ctx)
  }

  fn activate(b: &Binding, _: &mut (), ctx: &mut impl LeafCtx, _: &Var) -> Result<Flow> {
    Ok(Flow::Next(activate_inc(*b, ctx)?))
  }
}

pub struct Add;

impl LeafShard for Add {
  type Compiled = Operand;
  no_state!(Operand);
  const DESC: ShardDesc = ADD_DESC;

  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<Operand>> {
    math::compose_binary(args, ctx, ADD_DESC.name, math::BinOp::Add)
  }

  fn activate(op: &Operand, _: &mut (), ctx: &mut impl LeafCtx, input: &Var) -> Result<Flow> {
    Ok(Flow::Next(math::arith(
      math::BinOp::Add,
      ADD_DESC.name,
      input,
      &op.get(ctx),
    )?))
  }
}

pub struct IsLess;

impl LeafShard for IsLess {
  type Compiled = Operand;
  no_state!(Operand);
  const DESC: ShardDesc = IS_LESS_DESC;

  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<Operand>> {
    compose_compare(args, ctx, Self::DESC.name)
  }

  fn activate(op: &Operand, _: &mut (), ctx: &mut impl LeafCtx, input: &Var) -> Result<Flow> {
    Ok(Flow::Next(Var::Bool(compare(input, op.get(ctx))?.is_lt())))
  }
}

pub struct IsMoreEqual;

impl LeafShard for IsMoreEqual {
  type Compiled = Operand;
  no_state!(Operand);
  const DESC: ShardDesc = IS_MORE_EQUAL_DESC;

  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<Operand>> {
    compose_compare(args, ctx, Self::DESC.name)
  }

  fn activate(op: &Operand, _: &mut (), ctx: &mut impl LeafCtx, input: &Var) -> Result<Flow> {
    Ok(Flow::Next(Var::Bool(compare(input, op.get(ctx))?.is_ge())))
  }
}

/// Ends the enclosing function or wire with the input.
pub struct Return;

impl LeafShard for Return {
  type Compiled = ();
  no_state!(());
  const DESC: ShardDesc = RETURN_DESC;

  fn compose(_: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<()>> {
    compose_return(ctx)
  }

  fn activate(_: &(), _: &mut (), _: &mut impl LeafCtx, input: &Var) -> Result<Flow> {
    Ok(Flow::Return(input.clone()))
  }
}

/// Test instrumentation, see [`ProbeMode`].
pub struct Probe;

impl LeafShard for Probe {
  type Compiled = ProbeCompiled;
  type State = InstanceId;
  const DESC: ShardDesc = PROBE_DESC;

  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<ProbeCompiled>> {
    compose_probe(args, ctx)
  }

  fn instantiate(c: &ProbeCompiled, ctx: &mut InstanceCtx) -> Result<InstanceId> {
    probe_instantiate(c, ctx.instance)
  }

  fn activate(
    c: &ProbeCompiled,
    instance: &mut InstanceId,
    _: &mut impl LeafCtx,
    input: &Var,
  ) -> Result<Flow> {
    probe_activate(c, *instance);
    Ok(Flow::Next(input.clone()))
  }

  fn cleanup(c: &ProbeCompiled, instance: &mut InstanceId, _: &mut CleanupCtx) {
    probe_cleanup(c, *instance);
  }
}
