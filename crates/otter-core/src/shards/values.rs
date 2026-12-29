//! Shards over single values: `Log`, `Stop`, `Count`, `Not`, comparisons
//! (`Is`, `IsNot`, `IsMore`, `IsLessEqual`, `IsAny`, `IsNone`,
//! `IsNotNone`), conversions (`ToString`, `ToInt`, `ToFloat`, `ToHex`,
//! `ToFloat2/3/4`, `ParseInt`, `ParseFloat`), type narrowing (`Expect*`)
//! `Time.Now`, `Time.Epoch`, `Time.EpochMs` and `Msg`. All leaf shards.

use std::sync::{Arc, OnceLock};
use std::time::Instant;

use super::leaf::{LeafShard, leaf_type};
use super::*;
use crate::compose_time::Meter;
use crate::instance::{InstanceCtx, LeafCtx};
use crate::shard::Flow;

pub static LOG: ShardType = leaf_type::<Log>();
pub static STOP: ShardType = leaf_type::<Stop>();
pub static IS: ShardType = leaf_type::<Equality<IsSpec>>();
pub static IS_NOT: ShardType = leaf_type::<Equality<IsNotSpec>>();
pub static IS_MORE: ShardType = leaf_type::<Ordered<IsMoreSpec>>();
pub static IS_LESS_EQUAL: ShardType = leaf_type::<Ordered<IsLessEqualSpec>>();
pub static IS_ANY: ShardType = leaf_type::<IsAny>();
pub static PARSE_INT: ShardType = leaf_type::<ParseInt>();
pub static COUNT: ShardType = leaf_type::<Pure<CountOp>>();
pub static NOT: ShardType = leaf_type::<Pure<NotOp>>();
pub static IS_NONE: ShardType = leaf_type::<Pure<IsNoneOp>>();
pub static IS_NOT_NONE: ShardType = leaf_type::<Pure<IsNotNoneOp>>();
pub static TIME_NOW: ShardType = leaf_type::<Pure<TimeNowOp>>();
pub static TIME_EPOCH: ShardType = leaf_type::<Pure<EpochOp<false>>>();
pub static TIME_EPOCH_MS: ShardType = leaf_type::<Pure<EpochOp<true>>>();
pub static MSG: ShardType = leaf_type::<Msg>();
pub static TO_STRING: ShardType = leaf_type::<Pure<ToStringOp>>();
pub static TO_INT: ShardType = leaf_type::<Pure<ToIntOp>>();
pub static TO_FLOAT: ShardType = leaf_type::<Pure<ToFloatOp>>();
pub static TO_HEX: ShardType = leaf_type::<Pure<ToHexOp>>();
pub static BYTES_TO_STRING: ShardType = leaf_type::<Pure<BytesToStringOp>>();
pub static STRING_TO_BYTES: ShardType = leaf_type::<Pure<StringToBytesOp>>();
pub static PARSE_FLOAT: ShardType = leaf_type::<Pure<ParseFloatOp>>();
pub static TO_FLOAT2: ShardType = leaf_type::<Pure<ToVector<2>>>();
pub static TO_FLOAT3: ShardType = leaf_type::<Pure<ToVector<3>>>();
pub static TO_FLOAT4: ShardType = leaf_type::<Pure<ToVector<4>>>();
pub static EXPECT_INT: ShardType = expect_type::<Expect<ExpectIntK>>();
pub static EXPECT_FLOAT: ShardType = expect_type::<Expect<ExpectFloatK>>();
pub static EXPECT_BOOL: ShardType = expect_type::<Expect<ExpectBoolK>>();
pub static EXPECT_STRING: ShardType = expect_type::<Expect<ExpectStringK>>();
pub static EXPECT_SEQ: ShardType = expect_type::<Expect<ExpectSeqK>>();
pub static EXPECT_TABLE: ShardType = expect_type::<Expect<ExpectTableK>>();
pub static EXPECT_FLOAT2: ShardType = expect_type::<Expect<ExpectFloat2K>>();
pub static EXPECT_FLOAT3: ShardType = expect_type::<Expect<ExpectFloat3K>>();
pub static EXPECT_FLOAT4: ShardType = expect_type::<Expect<ExpectFloat4K>>();

pub(crate) fn mismatch(name: &str, input: Type, expected: &[TypeName]) -> Error {
  let names: Vec<&str> = expected.iter().map(|t| t.name()).collect();
  Error::Diagnostic(Box::new(
    Diagnostic::new(
      Phase::Compose,
      "input-type-mismatch",
      "input-type-mismatch",
      format!("{name} needs {} input, got {input}", names.join(" or ")),
    )
    .shard(name)
    .types(
      Some(TypeRef::of(input)),
      expected.iter().copied().map(TypeRef::named).collect(),
    ),
  ))
}

/// The language's equality (`Is`): floats compare by value (unlike the
/// bitwise identity `Var` implements for cache keys), containers deeply.
pub fn values_equal(a: &Var, b: &Var) -> bool {
  match (a, b) {
    (Var::Float(x), Var::Float(y)) => x == y,
    // Numbers compare by value across Int and Float.
    (Var::Int(x), Var::Float(y)) | (Var::Float(y), Var::Int(x)) => {
      cmp_int_float(*x, *y) == Some(std::cmp::Ordering::Equal)
    }
    (Var::Float2(x), Var::Float2(y)) => x == y,
    (Var::Float3(x), Var::Float3(y)) => x == y,
    (Var::Float4(x), Var::Float4(y)) => x == y,
    (Var::Seq(x), Var::Seq(y)) => {
      if x.len() != y.len() {
        return false;
      }
      for (a, b) in x.iter().zip(y.iter()) {
        if !values_equal(a, b) {
          return false;
        }
      }
      true
    }
    (Var::Table(x), Var::Table(y)) => {
      if x.len() != y.len() {
        return false;
      }
      for (k, v) in x.iter() {
        match y.get(k) {
          Some(w) if values_equal(v, w) => {}
          _ => return false,
        }
      }
      true
    }
    _ => a == b,
  }
}

/// Whether values of these types can ever be equal under [`values_equal`]:
/// numbers mix, and sequences, tables and unions are compared member by
/// member (`[Int]` can equal `[Float]`).
pub(crate) fn comparable(a: Type, b: Type) -> bool {
  if a == b {
    return true;
  }
  let number = |d: &TypeDesc| matches!(d, TypeDesc::Int | TypeDesc::Float);
  match (a.desc(), b.desc()) {
    (TypeDesc::Any, _) | (_, TypeDesc::Any) => true,
    (TypeDesc::Union(members), _) => members.iter().any(|m| comparable(*m, b)),
    (_, TypeDesc::Union(members)) => members.iter().any(|m| comparable(a, *m)),
    (x, y) if number(x) && number(y) => true,
    (TypeDesc::Seq(x), TypeDesc::Seq(y)) => comparable(*x, *y),
    (TypeDesc::Table(x), TypeDesc::Table(y)) => {
      let common = x.keys.iter().all(|(k, t)| match y.get(k) {
        Some(u) => comparable(*t, u),
        // A fixed table lacking the key can never equal one that has it.
        None => y.rest.is_some(),
      });
      let other = y.keys.iter().all(|(k, _)| x.get(k).is_some());
      common && other
    }
    _ => false,
  }
}

// --- Log ---

pub static LOG_PARAMS: &[ParamDecl] = &[decl(
  "prefix",
  crate::shard_doc!("Text written before the value, as `prefix: value`."),
  Forms::LITERAL,
  &[TypeName::String],
  Requirement::Optional,
)];

pub const LOG_DESC: ShardDesc = ShardDesc {
  name: "Log",
  version: 1,
  summary: crate::shard_doc!("Writes the input to the log and passes it through."),
  help: crate::shard_doc!(
    "Values print as text: strings as they are, whole floats without `.0`, other floats exact. With a `prefix` the line is `prefix: value`."
  ),
  params: Params::Declared(LOG_PARAMS),
  input: InputDesc::Any,
  output: OutputDesc::Passthrough,
  targets: Targets::All,
  aliases: &[],
  effects: crate::signature::Effects::IO,
  lifetime: crate::signature::Lifetime::Stateless,
};

pub struct Log;

impl LeafShard for Log {
  type Compiled = Option<Arc<str>>;
  type State = ();
  const DESC: ShardDesc = LOG_DESC;

  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<Self::Compiled>> {
    Ok(Composed {
      compiled: args.string("prefix").map(Arc::from),
      output: ctx.input(),
    })
  }

  fn instantiate(_: &Self::Compiled, _: &mut InstanceCtx) -> Result<()> {
    Ok(())
  }

  fn activate(
    prefix: &Self::Compiled,
    _: &mut (),
    ctx: &mut impl LeafCtx,
    input: &Var,
  ) -> Result<Flow> {
    let value = input.text();
    crate::log::emit_line(crate::log::Line {
      text: match prefix {
        Some(p) => format!("{p}: {value}"),
        None => value,
      },
      instance: Some(ctx.instance()),
    });
    Ok(Flow::Next(input.clone()))
  }
}

// --- Stop ---

pub static STOP_PARAMS: &[ParamDecl] = &[instances::handle_param(Requirement::Optional)];

pub const STOP_DESC: ShardDesc = ShardDesc {
  name: "Stop",
  version: 1,
  summary: crate::shard_doc!("Ends this instance, or a spawned one."),
  help: crate::shard_doc!(
    "Without `wire`: stops the running instance (a looped wire does not restart); its outcome is Stopped, and nothing after Stop runs. With `wire`: asks the mesh to stop that instance, in this tick (its outcome is Stopped, and the instances it owns are cancelled), and passes its input through; stopping an instance that already ended does nothing."
  ),
  params: Params::Declared(STOP_PARAMS),
  input: InputDesc::Any,
  output: OutputDesc::Dynamic(crate::shard_doc!(
    "without `wire`, none: nothing after it runs (type Never); with it, the input"
  )),
  targets: Targets::All,
  aliases: &[],
  effects: crate::signature::Effects::NONE,
  lifetime: crate::signature::Lifetime::Stateless,
};

pub struct Stop;

impl LeafShard for Stop {
  /// The variable holding the instance to stop; `None` stops this one.
  type Compiled = Option<Binding>;
  type State = ();
  const DESC: ShardDesc = STOP_DESC;

  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<Option<Binding>>> {
    if args.get("wire").is_some() {
      return Ok(Composed {
        compiled: Some(instances::compose_handle(args, "Stop", ctx)?),
        output: ctx.input(),
      });
    }
    // Never produces a value: a flow ending in Stop fits any expected type.
    Ok(Composed {
      compiled: None,
      output: Type::never(),
    })
  }

  fn instantiate(_: &Option<Binding>, _: &mut InstanceCtx) -> Result<()> {
    Ok(())
  }

  fn activate(
    handle: &Option<Binding>,
    _: &mut (),
    ctx: &mut impl LeafCtx,
    input: &Var,
  ) -> Result<Flow> {
    let Some(handle) = handle else {
      return Ok(Flow::Stop);
    };
    let value = ctx.get(*handle);
    crate::wire_instance::completion_of(&value)?.request(crate::wire_instance::Request::Stop);
    Ok(Flow::Next(input.clone()))
  }
}

// --- Is, IsNot ---

pub static EQUALITY_PARAMS: &[ParamDecl] = &[decl(
  "operand",
  crate::shard_doc!("The value to compare with: a literal, or a variable read at activation."),
  OPERAND,
  &[],
  Requirement::Required,
)];

pub trait EqualitySpec: 'static {
  const DESC: ShardDesc;
  const EQUAL: bool;
}

pub struct IsSpec;
pub struct IsNotSpec;

impl EqualitySpec for IsSpec {
  const DESC: ShardDesc = ShardDesc {
    name: "Is",
    version: 1,
    summary: crate::shard_doc!("Outputs whether the input equals the operand."),
    help: crate::shard_doc!(
      "Numbers compare by value (1 Is 1.0), sequences and tables element by element. The types must be able to match."
    ),
    params: Params::Declared(EQUALITY_PARAMS),
    input: InputDesc::Any,
    output: OutputDesc::Fixed(TypeName::Bool),
    targets: Targets::All,
    aliases: &[],
    effects: crate::signature::Effects::NONE,
    lifetime: crate::signature::Lifetime::Stateless,
  };
  const EQUAL: bool = true;
}

impl EqualitySpec for IsNotSpec {
  const DESC: ShardDesc = ShardDesc {
    name: "IsNot",
    version: 1,
    summary: crate::shard_doc!("Outputs whether the input differs from the operand."),
    help: crate::shard_doc!("The negation of Is, with the same type rules."),
    params: Params::Declared(EQUALITY_PARAMS),
    input: InputDesc::Any,
    output: OutputDesc::Fixed(TypeName::Bool),
    targets: Targets::All,
    aliases: &[],
    effects: crate::signature::Effects::NONE,
    lifetime: crate::signature::Lifetime::Stateless,
  };
  const EQUAL: bool = false;
}

pub struct Equality<S>(std::marker::PhantomData<S>);

impl<S: EqualitySpec> LeafShard for Equality<S> {
  type Compiled = Operand;
  type State = ();
  const DESC: ShardDesc = S::DESC;

  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<Operand>> {
    let (operand, ty) = Operand::compose_arg(args, "operand", S::DESC.name, ctx)?;
    let input = ctx.input();
    if !comparable(input, ty) {
      return Err(Error::Diagnostic(Box::new(
        Diagnostic::new(
          Phase::Compose,
          "input-type-mismatch",
          "input-type-mismatch",
          format!("{input} and {ty} can never be equal"),
        )
        .shard(S::DESC.name)
        .param("operand", Some(0))
        .types(Some(TypeRef::of(input)), vec![TypeRef::of(ty)]),
      )));
    }
    Ok(Composed {
      compiled: operand,
      output: Type::bool(),
    })
  }

  fn instantiate(_: &Operand, _: &mut InstanceCtx) -> Result<()> {
    Ok(())
  }

  fn activate(op: &Operand, _: &mut (), ctx: &mut impl LeafCtx, input: &Var) -> Result<Flow> {
    let operand = op.get(ctx);
    if let Some(meter) = ctx.meter() {
      meter.traverse(input)?;
      meter.traverse(&operand)?;
    }
    Ok(Flow::Next(Var::Bool(
      values_equal(input, &operand) == S::EQUAL,
    )))
  }
}

// --- IsMore, IsLessEqual ---

pub static ORDERED_PARAMS: &[ParamDecl] = &[decl(
  "operand",
  crate::shard_doc!(
    "The value to compare the input with: a literal, or a variable read at activation."
  ),
  OPERAND,
  COMPARABLE,
  Requirement::Required,
)];

pub trait OrderedSpec: 'static {
  const DESC: ShardDesc;
  fn holds(o: std::cmp::Ordering) -> bool;
}

pub struct IsMoreSpec;
pub struct IsLessEqualSpec;

const fn ordered_desc(name: &'static str, summary: &'static str) -> ShardDesc {
  ShardDesc {
    name,
    version: 1,
    summary,
    help: crate::shard_doc!(
      "The input and the operand are Ints or Floats, mixed freely (compared by value). Comparing NaN is an activation error."
    ),
    params: Params::Declared(ORDERED_PARAMS),
    input: InputDesc::Types(COMPARABLE),
    output: OutputDesc::Fixed(TypeName::Bool),
    targets: Targets::All,
    aliases: &[],
    effects: crate::signature::Effects::NONE,
    lifetime: crate::signature::Lifetime::Stateless,
  }
}

impl OrderedSpec for IsMoreSpec {
  const DESC: ShardDesc = ordered_desc(
    "IsMore",
    crate::shard_doc!("Outputs whether the input is greater than the operand."),
  );
  fn holds(o: std::cmp::Ordering) -> bool {
    o.is_gt()
  }
}

impl OrderedSpec for IsLessEqualSpec {
  const DESC: ShardDesc = ordered_desc(
    "IsLessEqual",
    crate::shard_doc!("Outputs whether the input is less than or equal to the operand."),
  );
  fn holds(o: std::cmp::Ordering) -> bool {
    o.is_le()
  }
}

pub struct Ordered<S>(std::marker::PhantomData<S>);

impl<S: OrderedSpec> LeafShard for Ordered<S> {
  type Compiled = Operand;
  type State = ();
  const DESC: ShardDesc = S::DESC;

  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<Operand>> {
    compose_compare(args, ctx, S::DESC.name)
  }

  fn instantiate(_: &Operand, _: &mut InstanceCtx) -> Result<()> {
    Ok(())
  }

  fn activate(op: &Operand, _: &mut (), ctx: &mut impl LeafCtx, input: &Var) -> Result<Flow> {
    Ok(Flow::Next(Var::Bool(S::holds(compare(
      input,
      op.get(ctx),
    )?))))
  }
}

// --- IsAny ---

pub static IS_ANY_PARAMS: &[ParamDecl] = &[decl(
  "values",
  crate::shard_doc!("The sequence to look in: a literal, or a variable read at activation."),
  OPERAND,
  &[TypeName::Seq],
  Requirement::Required,
)];

pub const IS_ANY_DESC: ShardDesc = ShardDesc {
  name: "IsAny",
  version: 1,
  summary: crate::shard_doc!("Outputs whether the input equals any element of a sequence."),
  help: crate::shard_doc!("Elements compare as in Is."),
  params: Params::Declared(IS_ANY_PARAMS),
  input: InputDesc::Any,
  output: OutputDesc::Fixed(TypeName::Bool),
  targets: Targets::All,
  aliases: &[],
  effects: crate::signature::Effects::NONE,
  lifetime: crate::signature::Lifetime::Stateless,
};

pub struct IsAny;

impl LeafShard for IsAny {
  type Compiled = Operand;
  type State = ();
  const DESC: ShardDesc = IS_ANY_DESC;

  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<Operand>> {
    let (operand, ty) = Operand::compose_arg(args, "values", "IsAny", ctx)?;
    let input = ctx.input();
    let element = match ty.desc() {
      TypeDesc::Seq(e) => *e,
      _ => {
        return Err(param_error(
          args,
          "IsAny",
          "values",
          "compose-error",
          "wrong-variable-type",
          format!("Values must be a sequence, got {ty}"),
        ));
      }
    };
    if !comparable(input, element) {
      return Err(param_error(
        args,
        "IsAny",
        "values",
        "input-type-mismatch",
        "input-type-mismatch",
        format!("{input} can never equal an element of {ty}"),
      ));
    }
    Ok(Composed {
      compiled: operand,
      output: Type::bool(),
    })
  }

  fn instantiate(_: &Operand, _: &mut InstanceCtx) -> Result<()> {
    Ok(())
  }

  fn activate(op: &Operand, _: &mut (), ctx: &mut impl LeafCtx, input: &Var) -> Result<Flow> {
    let values = op.get(ctx);
    if let Some(meter) = ctx.meter() {
      meter.traverse(input)?;
      meter.traverse(&values)?;
    }
    let Var::Seq(items) = &values else {
      return Err(Error::Activation("IsAny: Values is not a sequence".into()));
    };
    let mut found = false;
    for item in items.iter() {
      if values_equal(input, item) {
        found = true;
        break;
      }
    }
    Ok(Flow::Next(Var::Bool(found)))
  }
}

// --- ParseInt ---

pub static PARSE_INT_PARAMS: &[ParamDecl] = &[decl(
  "base",
  crate::shard_doc!("The base, 2 to 36."),
  Forms::LITERAL,
  &[TypeName::Int],
  Requirement::Default(DefaultValue::Int(10)),
)];

pub const PARSE_INT_DESC: ShardDesc = ShardDesc {
  name: "ParseInt",
  version: 1,
  summary: crate::shard_doc!("Parses a string as an Int."),
  help: crate::shard_doc!(
    "Surrounding whitespace is ignored. Text that is not a number in `base` is an activation error."
  ),
  params: Params::Declared(PARSE_INT_PARAMS),
  input: InputDesc::Types(&[TypeName::String]),
  output: OutputDesc::Fixed(TypeName::Int),
  targets: Targets::All,
  aliases: &[],
  effects: crate::signature::Effects::NONE,
  lifetime: crate::signature::Lifetime::Stateless,
};

pub struct ParseInt;

impl LeafShard for ParseInt {
  type Compiled = u32;
  type State = ();
  const DESC: ShardDesc = PARSE_INT_DESC;

  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<u32>> {
    let input = ctx.input();
    if input != Type::string() {
      return Err(mismatch("ParseInt", input, &[TypeName::String]));
    }
    let base = args.int("base").unwrap_or(10);
    if !(2..=36).contains(&base) {
      return Err(param_error(
        args,
        "ParseInt",
        "base",
        "compose-error",
        "invalid-value",
        format!("Base must be between 2 and 36, got {base}"),
      ));
    }
    Ok(Composed {
      compiled: base as u32,
      output: Type::int(),
    })
  }

  fn instantiate(_: &u32, _: &mut InstanceCtx) -> Result<()> {
    Ok(())
  }

  fn activate(base: &u32, _: &mut (), ctx: &mut impl LeafCtx, input: &Var) -> Result<Flow> {
    if let Some(meter) = ctx.meter() {
      meter_bytes(input, meter)?;
    }
    let Var::String(s) = input else {
      return Err(Error::Activation("ParseInt: input is not a string".into()));
    };
    match i64::from_str_radix(s.trim(), *base) {
      Ok(i) => Ok(Flow::Next(Var::Int(i))),
      Err(_) => Err(Error::Activation(format!(
        "ParseInt: {} is not an Int in base {base}",
        quoted(s)
      ))),
    }
  }
}

// --- pure input-to-output shards ---

/// A shard without parameters whose output depends only on its input.
pub trait PureOp: 'static {
  const DESC: ShardDesc;
  /// The output type for an input type, or the accepted input types.
  fn output(input: Type) -> std::result::Result<Type, &'static [TypeName]>;
  fn apply(input: &Var) -> Result<Var>;
  /// `apply`, on an input that may be changed into the output.
  fn apply_owned(input: &mut Var) -> Result<Var> {
    Self::apply(input)
  }
  /// In a compose-time evaluation, charges the work `apply` does beyond
  /// constant (`compose_time`'s list): by default none.
  fn meter(_input: &Var, _meter: &Meter) -> Result<()> {
    Ok(())
  }
}

/// A sequence's elements or a table's entries, charged as the work of looking
/// at each.
pub(crate) fn meter_elements(input: &Var, meter: &Meter) -> Result<()> {
  if !meter.sizes() {
    return Ok(());
  }
  meter.charge(match input {
    Var::Seq(items) => items.len(),
    Var::Table(table) => table.len(),
    _ => 0,
  } as u64)
}

/// A string's bytes, charged as the work of reading it through.
pub(crate) fn meter_bytes(input: &Var, meter: &Meter) -> Result<()> {
  let len = match input {
    Var::String(s) => s.len(),
    Var::Bytes(b) => b.len(),
    _ => return Ok(()),
  };
  meter.charge((len / crate::compose_time::TRAVERSAL_BYTES) as u64)?;
  Ok(())
}

pub struct Pure<P>(std::marker::PhantomData<P>);

impl<P: PureOp> LeafShard for Pure<P> {
  type Compiled = ();
  type State = ();
  const DESC: ShardDesc = P::DESC;

  fn compose(_: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<()>> {
    let input = ctx.input();
    match P::output(input) {
      Ok(output) => Ok(Composed {
        compiled: (),
        output,
      }),
      Err(expected) => Err(mismatch(P::DESC.name, input, expected)),
    }
  }

  fn instantiate(_: &(), _: &mut InstanceCtx) -> Result<()> {
    Ok(())
  }

  fn activate(_: &(), _: &mut (), ctx: &mut impl LeafCtx, input: &Var) -> Result<Flow> {
    if let Some(meter) = ctx.meter() {
      P::meter(input, meter)?;
    }
    P::apply(input).map(Flow::Next)
  }

  fn activate_owned(_: &(), _: &mut (), ctx: &mut impl LeafCtx, input: &mut Var) -> Result<Flow> {
    if let Some(meter) = ctx.meter() {
      P::meter(input, meter)?;
    }
    P::apply_owned(input).map(Flow::Next)
  }
}

pub(crate) const fn pure_desc(
  name: &'static str,
  summary: &'static str,
  help: &'static str,
  input: InputDesc,
  output: OutputDesc,
) -> ShardDesc {
  ShardDesc {
    name,
    version: 1,
    summary,
    help,
    params: Params::Declared(&[]),
    input,
    output,
    targets: Targets::All,
    aliases: &[],
    effects: crate::signature::Effects::NONE,
    lifetime: crate::signature::Lifetime::Stateless,
  }
}

/// `Ok(out)` when `input` is one of `accepted`.
pub(crate) fn one_of(
  input: Type,
  accepted: &'static [TypeName],
  out: Type,
) -> std::result::Result<Type, &'static [TypeName]> {
  if accepted.iter().any(|t| t.matches(input)) && input != Type::any() {
    Ok(out)
  } else {
    Err(accepted)
  }
}

/// How much of a value a message shows, in characters. What a message holds is
/// of a fixed size for it: a failure may be caught, and the next one made.
const SHOWN: usize = 200;

/// The start of a long text.
fn start_of(text: &str) -> Option<&str> {
  let (end, _) = text.char_indices().nth(SHOWN)?;
  Some(&text[..end])
}

/// A text for a message, in quotes; the start of a long one.
#[cold]
pub(crate) fn quoted(text: &str) -> String {
  match start_of(text) {
    None => format!("{text:?}"),
    Some(start) => format!("{start:?}… ({} bytes)", text.len()),
  }
}

/// A text for a message as it is; the start of a long one.
#[cold]
pub(crate) fn cut(text: &str) -> String {
  match start_of(text) {
    None => text.into(),
    Some(start) => format!("{start}… ({} bytes)", text.len()),
  }
}

/// A value for a message; the start of a long one.
#[cold]
pub(crate) fn shown(value: &Var) -> String {
  match value {
    // Not copied first.
    Var::String(text) => cut(text),
    value => cut(&value.to_string()),
  }
}

/// A value's type for a message, as `Type` prints it. No type is made for
/// it: types stay for the life of the process, and a failure that is caught
/// in a loop would leave one each time. Of a value with many parts, the first
/// hundred are looked at, and `…` stands for the others.
#[cold]
pub(crate) fn type_shown(value: &Var) -> String {
  let mut left = 100;
  let mut text = String::new();
  Said::of(value, &mut left).write(&mut text);
  match start_of(&text) {
    None => text,
    Some(start) => format!("{start}…"),
  }
}

/// What a type is, by itself. Ordered as types are in a union
/// (`types::structural_cmp`).
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Said {
  Any,
  Bool,
  Int,
  Float,
  Float2,
  Float3,
  Float4,
  String,
  Seq(Box<Said>),
  Table(Vec<(Arc<str>, Said)>),
  Union(Vec<Said>),
  None,
  Bytes,
  Object(&'static str),
  /// Parts not looked at.
  More,
}

impl Said {
  fn of(value: &Var, left: &mut usize) -> Said {
    if *left == 0 {
      return Said::More;
    }
    *left -= 1;
    match value {
      Var::None => Said::None,
      Var::Bool(_) => Said::Bool,
      Var::Int(_) => Said::Int,
      Var::Float(_) => Said::Float,
      Var::Float2(_) => Said::Float2,
      Var::Float3(_) => Said::Float3,
      Var::Float4(_) => Said::Float4,
      Var::String(_) => Said::String,
      Var::Bytes(_) => Said::Bytes,
      Var::Object(o) => Said::Object(o.object_type().name),
      Var::Seq(items) => {
        let mut members = Vec::new();
        for item in items.iter() {
          let member = Said::of(item, left);
          let done = member == Said::More;
          if !members.contains(&member) {
            members.push(member);
          }
          if done {
            break;
          }
        }
        members.sort();
        Said::Seq(Box::new(match members.len() {
          0 => Said::Any,
          1 => members.remove(0),
          _ => Said::Union(members),
        }))
      }
      Var::Table(table) => {
        let mut entries = Vec::new();
        for i in 0..table.len() {
          let (Some(key), Some(value)) = (table.key_at(i), table.slot(i)) else {
            break;
          };
          let member = Said::of(value, left);
          let done = member == Said::More;
          entries.push((key.clone(), member));
          if done {
            break;
          }
        }
        Said::Table(entries)
      }
    }
  }

  fn write(&self, out: &mut String) {
    // No more is shown.
    if out.len() > 4 * SHOWN {
      return;
    }
    match self {
      Said::Any => out.push_str("Any"),
      Said::Bool => out.push_str("Bool"),
      Said::Int => out.push_str("Int"),
      Said::Float => out.push_str("Float"),
      Said::Float2 => out.push_str("Float2"),
      Said::Float3 => out.push_str("Float3"),
      Said::Float4 => out.push_str("Float4"),
      Said::String => out.push_str("String"),
      Said::None => out.push_str("None"),
      Said::Bytes => out.push_str("Bytes"),
      Said::Object(name) => out.push_str(name),
      Said::More => out.push('…'),
      Said::Seq(inner) => {
        out.push('[');
        inner.nested(out);
        out.push(']');
      }
      Said::Table(entries) => {
        out.push('{');
        for (i, (key, value)) in entries.iter().enumerate() {
          if i > 0 {
            out.push(' ');
          }
          if *value == Said::More {
            out.push('…');
            break;
          }
          match start_of(key) {
            None => out.push_str(&crate::types::key_text(key)),
            Some(start) => out.push_str(start),
          }
          out.push_str(": ");
          value.nested(out);
        }
        out.push('}');
      }
      Said::Union(members) => {
        for (i, member) in members.iter().enumerate() {
          if i > 0 {
            out.push_str(" | ");
          }
          member.nested(out);
        }
      }
    }
  }

  fn nested(&self, out: &mut String) {
    let union = matches!(self, Said::Union(_));
    if union {
      out.push('(');
    }
    self.write(out);
    if union {
      out.push(')');
    }
  }
}

pub(crate) fn fail(name: &str, what: &str) -> Error {
  Error::Activation(format!("{name}: {what}"))
}

/// How many characters a text has. In a short one counted byte by byte: the
/// standard count prepares more than that costs.
pub(crate) fn characters(text: &str) -> i64 {
  if text.len() > 32 {
    return text.chars().count() as i64;
  }
  // All but the bytes that go on with a character.
  text.bytes().filter(|b| b & 0xc0 != 0x80).count() as i64
}

pub struct CountOp;
impl PureOp for CountOp {
  const DESC: ShardDesc = pure_desc(
    "Count",
    crate::shard_doc!(
      "Outputs how many elements a sequence or table has, characters a string has, or bytes a byte string has."
    ),
    "",
    InputDesc::Types(COUNTED),
    OutputDesc::Fixed(TypeName::Int),
  );
  fn output(input: Type) -> std::result::Result<Type, &'static [TypeName]> {
    one_of(input, COUNTED, Type::int())
  }
  fn apply(input: &Var) -> Result<Var> {
    Ok(Var::Int(match input {
      Var::Seq(s) => s.len() as i64,
      Var::Table(t) => t.len() as i64,
      Var::String(s) => characters(s),
      Var::Bytes(b) => b.len() as i64,
      _ => return Err(fail("Count", "input type mismatch")),
    }))
  }
  fn meter(input: &Var, meter: &Meter) -> Result<()> {
    meter_bytes(input, meter)
  }
}

pub struct NotOp;
impl PureOp for NotOp {
  const DESC: ShardDesc = pure_desc(
    "Not",
    crate::shard_doc!("Negates a Bool."),
    "",
    InputDesc::Types(&[TypeName::Bool]),
    OutputDesc::Fixed(TypeName::Bool),
  );
  fn output(input: Type) -> std::result::Result<Type, &'static [TypeName]> {
    one_of(input, &[TypeName::Bool], Type::bool())
  }
  fn apply(input: &Var) -> Result<Var> {
    match input {
      Var::Bool(b) => Ok(Var::Bool(!b)),
      _ => Err(fail("Not", "input is not a Bool")),
    }
  }
}

pub struct IsNoneOp;
impl PureOp for IsNoneOp {
  const DESC: ShardDesc = pure_desc(
    "IsNone",
    crate::shard_doc!("Outputs whether the input is none."),
    "",
    InputDesc::Any,
    OutputDesc::Fixed(TypeName::Bool),
  );
  fn output(_: Type) -> std::result::Result<Type, &'static [TypeName]> {
    Ok(Type::bool())
  }
  fn apply(input: &Var) -> Result<Var> {
    Ok(Var::Bool(matches!(input, Var::None)))
  }
}

pub struct IsNotNoneOp;
impl PureOp for IsNotNoneOp {
  const DESC: ShardDesc = pure_desc(
    "IsNotNone",
    crate::shard_doc!("Outputs whether the input is not none."),
    "",
    InputDesc::Any,
    OutputDesc::Fixed(TypeName::Bool),
  );
  fn output(_: Type) -> std::result::Result<Type, &'static [TypeName]> {
    Ok(Type::bool())
  }
  fn apply(input: &Var) -> Result<Var> {
    Ok(Var::Bool(!matches!(input, Var::None)))
  }
}

pub struct TimeNowOp;
impl PureOp for TimeNowOp {
  const DESC: ShardDesc = ShardDesc {
    effects: crate::signature::Effects::TIME,
    ..pure_desc(
      "Time.Now",
      crate::shard_doc!("Outputs the time in seconds, from a monotonic clock."),
      crate::shard_doc!(
        "Ignores its input. The value counts from an arbitrary start (the first use in the process): use it for differences, not dates."
      ),
      InputDesc::Ignored,
      OutputDesc::Fixed(TypeName::Float),
    )
  };
  fn output(_: Type) -> std::result::Result<Type, &'static [TypeName]> {
    Ok(Type::float())
  }
  fn apply(_: &Var) -> Result<Var> {
    static START: OnceLock<Instant> = OnceLock::new();
    Ok(Var::Float(
      START.get_or_init(Instant::now).elapsed().as_secs_f64(),
    ))
  }
}

/// `Time.Epoch` (seconds) and `Time.EpochMs` (milliseconds): the wall
/// clock since the Unix epoch.
pub struct EpochOp<const MS: bool>;
impl<const MS: bool> EpochOp<MS> {
  const NAME: &'static str = if MS { "Time.EpochMs" } else { "Time.Epoch" };
}
impl<const MS: bool> PureOp for EpochOp<MS> {
  const DESC: ShardDesc = ShardDesc {
    effects: crate::signature::Effects::TIME,
    ..pure_desc(
      Self::NAME,
      if MS {
        crate::shard_doc!("Outputs the wall-clock time in whole milliseconds since the Unix epoch.")
      } else {
        crate::shard_doc!("Outputs the wall-clock time in whole seconds since the Unix epoch.")
      },
      crate::shard_doc!(
        "Ignores its input. UTC, from the system clock, so it can jump when the clock is set: measure durations with `Time.Now`. A clock set before 1970 is an activation error."
      ),
      InputDesc::Ignored,
      OutputDesc::Fixed(TypeName::Int),
    )
  };
  fn output(_: Type) -> std::result::Result<Type, &'static [TypeName]> {
    Ok(Type::int())
  }
  fn apply(_: &Var) -> Result<Var> {
    let since = std::time::SystemTime::now()
      .duration_since(std::time::UNIX_EPOCH)
      .map_err(|_| fail(Self::NAME, "the system clock is set before 1970"))?;
    let value = if MS {
      since.as_millis()
    } else {
      u128::from(since.as_secs())
    };
    i64::try_from(value)
      .map(Var::Int)
      .map_err(|_| fail(Self::NAME, "the time does not fit in an Int"))
  }
}

// --- Msg ---

pub static MSG_PARAMS: &[ParamDecl] = &[
  decl(
    "message",
    crate::shard_doc!("The text to write: a String literal or variable."),
    OPERAND,
    &[TypeName::String],
    Requirement::Required,
  ),
  decl(
    "level",
    crate::shard_doc!(
      "How severe the message is: \"trace\", \"debug\", \"info\", \"warning\" or \"error\"."
    ),
    Forms::LITERAL,
    &[TypeName::String],
    Requirement::Default(DefaultValue::Str("info")),
  ),
];

pub const MSG_DESC: ShardDesc = ShardDesc {
  name: "Msg",
  version: 1,
  summary: crate::shard_doc!(
    "Writes a message to the log at a level and passes its input through."
  ),
  help: crate::shard_doc!(
    "The input is not written (`Log` writes it). An `info` line is the message as it is; other levels are prefixed with theirs (`[warning] low disk`). Messages less severe than the process's threshold (`otter_core::log::set_level`, `info` by default) are dropped."
  ),
  params: Params::Declared(MSG_PARAMS),
  input: InputDesc::Any,
  output: OutputDesc::Passthrough,
  targets: Targets::All,
  aliases: &[],
  effects: crate::signature::Effects::IO,
  lifetime: crate::signature::Lifetime::Stateless,
};

pub struct MsgCompiled {
  message: Operand,
  level: crate::log::Level,
}

pub struct Msg;

impl LeafShard for Msg {
  type Compiled = MsgCompiled;
  type State = ();
  const DESC: ShardDesc = MSG_DESC;

  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<MsgCompiled>> {
    let (message, _) = Operand::compose_arg(args, "message", "Msg", ctx)?;
    let name = args.string("level").unwrap_or("info");
    let Some(level) = crate::log::Level::from_name(name) else {
      return Err(param_error(
        args,
        "Msg",
        "level",
        "compose-error",
        "invalid-argument-value",
        format!(
          "unknown level {name:?}; use \"trace\", \"debug\", \"info\", \"warning\" or \"error\""
        ),
      ));
    };
    Ok(Composed {
      compiled: MsgCompiled { message, level },
      output: ctx.input(),
    })
  }

  fn instantiate(_: &MsgCompiled, _: &mut InstanceCtx) -> Result<()> {
    Ok(())
  }

  fn activate(c: &MsgCompiled, _: &mut (), ctx: &mut impl LeafCtx, input: &Var) -> Result<Flow> {
    let message = c.message.get(ctx);
    match message.as_str() {
      Some(text) => crate::log::emit_at(c.level, text, Some(ctx.instance())),
      None => crate::log::emit_at(c.level, &message.text(), Some(ctx.instance())),
    }
    Ok(Flow::Next(input.clone()))
  }
}

pub struct ToStringOp;
impl PureOp for ToStringOp {
  const DESC: ShardDesc = pure_desc(
    "ToString",
    crate::shard_doc!("Converts the input to a string."),
    crate::shard_doc!(
      "A string stays as it is; other values as text (whole floats without `.0`, other floats exact, strings inside sequences as they are)."
    ),
    InputDesc::Any,
    OutputDesc::Fixed(TypeName::String),
  );
  fn output(_: Type) -> std::result::Result<Type, &'static [TypeName]> {
    Ok(Type::string())
  }
  fn apply(input: &Var) -> Result<Var> {
    Ok(match input {
      Var::String(_) => input.clone(),
      Var::Int(n) => Var::string(crate::var::Decimal::new(*n).as_str()),
      other => {
        return crate::var::build_text(|out| {
          crate::var::write_text(other, out);
          Ok(())
        });
      }
    })
  }
  fn meter(input: &Var, meter: &Meter) -> Result<()> {
    if !matches!(input, Var::String(_)) {
      let bytes = meter.traverse(input)?;
      meter.allocate(bytes)?;
    }
    Ok(())
  }
}

const SCALARS: &[TypeName] = &[
  TypeName::Int,
  TypeName::Float,
  TypeName::Bool,
  TypeName::String,
];

/// A text of up to 18 digits, with a sign before them or not, and nothing
/// else, which cannot overflow: most texts that are an Int.
#[inline]
pub(crate) fn decimal(text: &str) -> Option<i64> {
  let (digits, negative) = match text.as_bytes() {
    [b'-', digits @ ..] => (digits, true),
    digits => (digits, false),
  };
  if digits.is_empty() || digits.len() > 18 {
    return None;
  }
  let mut n = 0i64;
  for digit in digits {
    let digit = digit.wrapping_sub(b'0');
    if digit > 9 {
      return None;
    }
    n = n * 10 + i64::from(digit);
  }
  Some(if negative { -n } else { n })
}

/// A text as a Float, or `None`. One that is a whole number with up to 15
/// digits is that number exactly (from Gemini's entry, dc86d09); not `-0`.
pub(crate) fn float_of(text: &str) -> Option<f64> {
  if text.len() <= 15
    && let Some(n) = decimal(text)
    && n != 0
  {
    return Some(n as f64);
  }
  text.trim().parse().ok()
}

pub struct ToIntOp;
impl PureOp for ToIntOp {
  const DESC: ShardDesc = pure_desc(
    "ToInt",
    crate::shard_doc!("Converts a number, Bool or string to an Int."),
    crate::shard_doc!(
      "A Float is truncated toward zero (NaN or out of range is an activation error); a string is parsed."
    ),
    InputDesc::Types(SCALARS),
    OutputDesc::Fixed(TypeName::Int),
  );
  fn output(input: Type) -> std::result::Result<Type, &'static [TypeName]> {
    one_of(input, SCALARS, Type::int())
  }
  fn apply(input: &Var) -> Result<Var> {
    Ok(Var::Int(match input {
      Var::Int(i) => *i,
      // The exact Int range: [-2^63, 2^63). NaN fails both comparisons.
      Var::Float(f) if *f >= -9_223_372_036_854_775_808.0 && *f < 9_223_372_036_854_775_808.0 => {
        *f as i64
      }
      Var::Float(f) => {
        return Err(fail(
          "ToInt",
          &format!("{f} is not representable as an Int"),
        ));
      }
      Var::Bool(b) => i64::from(*b),
      Var::String(s) => match decimal(s).or_else(|| s.trim().parse().ok()) {
        Some(i) => i,
        None => return Err(fail("ToInt", &format!("{} is not an Int", quoted(s)))),
      },
      _ => return Err(fail("ToInt", "input type mismatch")),
    }))
  }
  fn meter(input: &Var, meter: &Meter) -> Result<()> {
    meter_bytes(input, meter)
  }
}

pub struct ToFloatOp;
impl PureOp for ToFloatOp {
  const DESC: ShardDesc = pure_desc(
    "ToFloat",
    crate::shard_doc!("Converts a number, Bool or string to a Float."),
    crate::shard_doc!("A string is parsed."),
    InputDesc::Types(SCALARS),
    OutputDesc::Fixed(TypeName::Float),
  );
  fn output(input: Type) -> std::result::Result<Type, &'static [TypeName]> {
    one_of(input, SCALARS, Type::float())
  }
  fn apply(input: &Var) -> Result<Var> {
    Ok(Var::Float(match input {
      Var::Int(i) => *i as f64,
      Var::Float(f) => *f,
      Var::Bool(b) => f64::from(u8::from(*b)),
      Var::String(s) => match float_of(s) {
        Some(f) => f,
        None => return Err(fail("ToFloat", &format!("{} is not a Float", quoted(s)))),
      },
      _ => return Err(fail("ToFloat", "input type mismatch")),
    }))
  }
  fn meter(input: &Var, meter: &Meter) -> Result<()> {
    meter_bytes(input, meter)
  }
}

pub struct ParseFloatOp;
impl PureOp for ParseFloatOp {
  const DESC: ShardDesc = pure_desc(
    "ParseFloat",
    crate::shard_doc!("Parses a string as a Float."),
    crate::shard_doc!(
      "Surrounding whitespace is ignored. Text that is not a number is an activation error."
    ),
    InputDesc::Types(&[TypeName::String]),
    OutputDesc::Fixed(TypeName::Float),
  );
  fn output(input: Type) -> std::result::Result<Type, &'static [TypeName]> {
    one_of(input, &[TypeName::String], Type::float())
  }
  fn apply(input: &Var) -> Result<Var> {
    match input {
      Var::String(s) => match float_of(s) {
        Some(f) => Ok(Var::Float(f)),
        None => Err(fail("ParseFloat", &format!("{} is not a Float", quoted(s)))),
      },
      _ => Err(fail("ParseFloat", "input is not a string")),
    }
  }
  fn meter(input: &Var, meter: &Meter) -> Result<()> {
    meter_bytes(input, meter)
  }
}

pub struct ToHexOp;
impl PureOp for ToHexOp {
  const DESC: ShardDesc = pure_desc(
    "ToHex",
    crate::shard_doc!("Writes an Int in hexadecimal, or a string's or byte string's bytes as hex."),
    crate::shard_doc!(
      "An Int becomes `0x` and its bits as an unsigned 64-bit number (addresses); a string or byte string becomes two hex digits per byte."
    ),
    InputDesc::Types(HEXED),
    OutputDesc::Fixed(TypeName::String),
  );
  fn output(input: Type) -> std::result::Result<Type, &'static [TypeName]> {
    one_of(input, HEXED, Type::string())
  }
  fn apply(input: &Var) -> Result<Var> {
    fn hex(bytes: &[u8]) -> String {
      use std::fmt::Write;
      let mut hex = String::with_capacity(2 * bytes.len());
      for b in bytes {
        let _ = write!(hex, "{b:02x}");
      }
      hex
    }
    Ok(Var::string(&match input {
      Var::Int(i) => format!("0x{:x}", *i as u64),
      Var::String(s) => hex(s.as_bytes()),
      Var::Bytes(b) => hex(b),
      _ => return Err(fail("ToHex", "input type mismatch")),
    }))
  }
  fn meter(input: &Var, meter: &Meter) -> Result<()> {
    match input {
      // `0x` and its digits.
      Var::Int(i) => meter.allocate(2 + (64 - i.leading_zeros()).max(1).div_ceil(4) as usize),
      Var::String(s) => meter.allocate(2 * s.len()),
      Var::Bytes(b) => meter.allocate(2 * b.len()),
      _ => Ok(()),
    }
  }
}

const COUNTED: &[TypeName] = &[
  TypeName::Seq,
  TypeName::Table,
  TypeName::String,
  TypeName::Bytes,
];
const HEXED: &[TypeName] = &[TypeName::Int, TypeName::String, TypeName::Bytes];

pub struct BytesToStringOp;
impl PureOp for BytesToStringOp {
  const DESC: ShardDesc = pure_desc(
    "BytesToString",
    crate::shard_doc!("Reads a byte string as UTF-8 text."),
    crate::shard_doc!("Fails when the bytes are not valid UTF-8."),
    InputDesc::Types(&[TypeName::Bytes]),
    OutputDesc::Fixed(TypeName::String),
  );
  fn output(input: Type) -> std::result::Result<Type, &'static [TypeName]> {
    one_of(input, &[TypeName::Bytes], Type::string())
  }
  fn apply(input: &Var) -> Result<Var> {
    let Var::Bytes(b) = input else {
      return Err(fail("BytesToString", "input type mismatch"));
    };
    match std::str::from_utf8(b) {
      Ok(text) => Ok(Var::string(text)),
      Err(err) => Err(fail("BytesToString", &format!("not UTF-8: {err}"))),
    }
  }
  fn meter(input: &Var, meter: &Meter) -> Result<()> {
    match input {
      Var::Bytes(b) => meter.allocate(b.len()),
      _ => Ok(()),
    }
  }
}

pub struct StringToBytesOp;
impl PureOp for StringToBytesOp {
  const DESC: ShardDesc = pure_desc(
    "StringToBytes",
    crate::shard_doc!("Outputs a string's UTF-8 bytes."),
    "",
    InputDesc::Types(&[TypeName::String]),
    OutputDesc::Fixed(TypeName::Bytes),
  );
  fn output(input: Type) -> std::result::Result<Type, &'static [TypeName]> {
    one_of(input, &[TypeName::String], Type::bytes())
  }
  fn apply(input: &Var) -> Result<Var> {
    match input {
      Var::String(s) => Ok(Var::bytes(s.as_bytes())),
      _ => Err(fail("StringToBytes", "input type mismatch")),
    }
  }
  fn meter(input: &Var, meter: &Meter) -> Result<()> {
    match input {
      Var::String(s) => meter.allocate(s.len()),
      _ => Ok(()),
    }
  }
}

/// `ToFloat2`, `ToFloat3`, `ToFloat4`: from another vector (dropping or
/// zero-filling components) or a sequence of numbers.
pub struct ToVector<const N: usize>;

const VECTOR_SOURCES: &[TypeName] = &[
  TypeName::Float2,
  TypeName::Float3,
  TypeName::Float4,
  TypeName::Seq,
];

impl<const N: usize> ToVector<N> {
  const NAME: &'static str = match N {
    2 => "ToFloat2",
    3 => "ToFloat3",
    _ => "ToFloat4",
  };
}

impl<const N: usize> PureOp for ToVector<N> {
  const DESC: ShardDesc = pure_desc(
    Self::NAME,
    crate::shard_doc!("Converts a vector or a sequence of numbers to a float vector."),
    crate::shard_doc!(
      "From a vector, extra components are dropped and missing ones are 0. From a sequence, it must hold exactly that many Ints or Floats (else an activation error)."
    ),
    InputDesc::Types(VECTOR_SOURCES),
    OutputDesc::Dynamic(crate::shard_doc!("the float vector")),
  );
  fn output(input: Type) -> std::result::Result<Type, &'static [TypeName]> {
    let out = match N {
      2 => Type::float2(),
      3 => Type::float3(),
      _ => Type::float4(),
    };
    one_of(input, VECTOR_SOURCES, out)
  }
  fn apply(input: &Var) -> Result<Var> {
    let mut c = [0.0f64; 4];
    match input {
      Var::Float2(v) => {
        for (i, x) in v.iter().enumerate() {
          c[i] = f64::from(*x);
        }
      }
      Var::Float3(v) => {
        for (i, x) in v.iter().enumerate() {
          c[i] = f64::from(*x);
        }
      }
      Var::Float4(v) => {
        for (i, x) in v.iter().enumerate() {
          c[i] = f64::from(*x);
        }
      }
      Var::Seq(items) if items.len() == N => {
        for (i, item) in items.iter().enumerate() {
          c[i] = match item {
            Var::Int(x) => *x as f64,
            Var::Float(x) => *x,
            _ => return Err(fail(Self::NAME, "sequence elements must be numbers")),
          };
        }
      }
      Var::Seq(items) => {
        return Err(fail(
          Self::NAME,
          &format!("needs {N} elements, got {}", items.len()),
        ));
      }
      _ => return Err(fail(Self::NAME, "input type mismatch")),
    }
    // Rounded once to f32; out-of-range values become infinite.
    let c = [c[0] as f32, c[1] as f32, c[2] as f32, c[3] as f32];
    Ok(match N {
      2 => Var::float2(c[0], c[1]),
      3 => Var::float3(c[0], c[1], c[2]),
      _ => Var::float4(c[0], c[1], c[2], c[3]),
    })
  }
}

// --- Expect* ---

/// The type an `Expect*` shard narrows to.
pub trait ExpectKind: 'static {
  const NAME: &'static str;
  const TARGET: TypeName;
  /// `[TARGET]`, for diagnostics.
  const TARGETS: &'static [TypeName];
  /// Whether a value has the type: its kind alone decides, since every
  /// target is a scalar, any sequence or any table (what `admits` would
  /// say, without walking the elements).
  fn is(value: &Var) -> bool;
}

macro_rules! expect_kind {
  ($kind:ident, $name:literal, $target:ident) => {
    pub struct $kind;
    impl ExpectKind for $kind {
      const NAME: &'static str = $name;
      const TARGET: TypeName = TypeName::$target;
      const TARGETS: &'static [TypeName] = &[TypeName::$target];
      #[inline(always)]
      fn is(value: &Var) -> bool {
        matches!(value, Var::$target(..))
      }
    }
  };
}

expect_kind!(ExpectIntK, "ExpectInt", Int);
expect_kind!(ExpectFloatK, "ExpectFloat", Float);
expect_kind!(ExpectBoolK, "ExpectBool", Bool);
expect_kind!(ExpectStringK, "ExpectString", String);
expect_kind!(ExpectSeqK, "ExpectSeq", Seq);
expect_kind!(ExpectTableK, "ExpectTable", Table);
expect_kind!(ExpectFloat2K, "ExpectFloat2", Float2);
expect_kind!(ExpectFloat3K, "ExpectFloat3", Float3);
expect_kind!(ExpectFloat4K, "ExpectFloat4", Float4);

pub struct Expect<K>(std::marker::PhantomData<K>);

impl<K: ExpectKind> PureOp for Expect<K> {
  const DESC: ShardDesc = pure_desc(
    K::NAME,
    crate::shard_doc!("Narrows the input to one type, failing at activation if it has another."),
    crate::shard_doc!(
      "The input's type must be able to hold the expected type: Any, or a union with a member of it. The output has the narrowed type; a value of another type is an activation error. With `default` (a literal or variable of the expected type), a value of another type, none included, outputs the default instead, as `Get(default:)` does: `args.limit | ExpectInt(default: 30)`. Shards that output fixed types need no Expect."
    ),
    InputDesc::Any,
    OutputDesc::Dynamic(crate::shard_doc!("the expected type")),
  );
  fn output(input: Type) -> std::result::Result<Type, &'static [TypeName]> {
    let target = K::TARGET.to_type();
    if target.accepts(input) {
      return Ok(input);
    }
    match input.desc() {
      TypeDesc::Any => Ok(target),
      TypeDesc::Union(members) => {
        let narrowed: Vec<Type> = members
          .iter()
          .copied()
          .filter(|m| target.accepts(*m))
          .collect();
        if narrowed.is_empty() {
          Err(K::TARGETS)
        } else {
          Ok(Type::union(narrowed))
        }
      }
      _ => Err(K::TARGETS),
    }
  }
  fn meter(input: &Var, meter: &Meter) -> Result<()> {
    // The check reads the elements or entries, not what they hold.
    let len = match input {
      Var::Seq(items) => items.len(),
      Var::Table(table) => table.len(),
      _ => 0,
    };
    meter.charge(len as u64)
  }
  fn apply(input: &Var) -> Result<Var> {
    narrowed(Self::admits, Self::reject, input)
  }
}

impl<K: ExpectKind> Narrowing for Expect<K> {
  fn target() -> Type {
    K::TARGET.to_type()
  }
  #[inline(always)]
  fn admits(input: &Var) -> bool {
    // Checked on the value: interning its type on every activation would
    // grow the type registry with every new shape.
    K::is(input)
  }
  fn reject(input: &Var) -> Error {
    fail(
      K::NAME,
      &format!("expected {}, got {}", K::TARGET.name(), type_shown(input)),
    )
  }
}

/// `apply` of a narrowing shard: the input when it is admitted.
#[inline(always)]
fn narrowed(admits: fn(&Var) -> bool, reject: fn(&Var) -> Error, input: &Var) -> Result<Var> {
  if admits(input) {
    Ok(input.clone())
  } else {
    Err(reject(input))
  }
}

/// A shard that narrows its input to one type (`Expect*`, `Expect*Seq`):
/// [`PureOp::output`] gives the narrowed type, `admits` checks a value.
pub trait Narrowing: PureOp {
  /// The expected type, which a `default:` must have.
  fn target() -> Type;
  fn admits(input: &Var) -> bool;
  /// The activation error for a value it does not admit.
  fn reject(input: &Var) -> Error;
}

pub static EXPECT_PARAMS: &[ParamDecl] = &[decl(
  "default",
  crate::shard_doc!(
    "Output this instead of failing when the value has another type (none included): a literal or a variable of the expected type."
  ),
  OPERAND,
  NONE_TYPES,
  Requirement::Optional,
)];

/// The shard type of a narrowing shard: without `default:` it composes to
/// the strict check's own node (`Pure<P>`, with nothing on its path for the
/// default), with one to [`Expecting`].
pub(crate) const fn expect_type<P: Narrowing>() -> ShardType {
  ShardType::new(Expecting::<P>::DESC).composed_by(compose_expect::<P>)
}

fn compose_expect<P: Narrowing>(
  args: &Args,
  ctx: &mut ComposeCtx<'_>,
  lifetime: crate::signature::Lifetime,
) -> Result<Composed<Arc<dyn crate::shard::CompiledNode>>> {
  if args.get("default").is_none() {
    crate::shard::compose_erased::<super::leaf::Leaf<Pure<P>>>(args, ctx, lifetime)
  } else {
    crate::shard::compose_erased::<super::leaf::Leaf<Expecting<P>>>(args, ctx, lifetime)
  }
}

/// A narrowing shard with a `default:` (as `Get(default:)`: a value of
/// another type gives the default).
pub struct Expecting<P>(std::marker::PhantomData<P>);

/// Whether `leaf` is the shard that expects a `K`, with a default or not.
pub(crate) fn expects<K: ExpectKind>(leaf: std::any::TypeId) -> bool {
  use std::any::TypeId;
  leaf == TypeId::of::<Pure<Expect<K>>>() || leaf == TypeId::of::<Expecting<Expect<K>>>()
}

impl<P: Narrowing> LeafShard for Expecting<P> {
  type Compiled = Option<Operand>;
  type State = ();
  const DESC: ShardDesc = ShardDesc {
    params: Params::Declared(EXPECT_PARAMS),
    ..P::DESC
  };

  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<Option<Operand>>> {
    let name = P::DESC.name;
    let input = ctx.input();
    let output = P::output(input).map_err(|expected| mismatch(name, input, expected))?;
    let Some((default, ty)) = Operand::compose_optional_arg(args, "default", name, ctx)? else {
      return Ok(Composed {
        compiled: None,
        output,
      });
    };
    // A literal is checked by value (`[]` is a sequence of any element,
    // which `ExpectIntSeq` still takes), a variable by its type.
    let fits = |t: Type| match &default {
      Operand::Const(v) => t.admits(v),
      Operand::Bound(_) => t.accepts(ty),
    };
    let target = P::target();
    if !fits(target) {
      let (code, what) = match &default {
        Operand::Const(_) => ("invalid-argument-value", "the default"),
        Operand::Bound(_) => ("wrong-variable-type", "the default's variable"),
      };
      return Err(param_error(
        args,
        name,
        "default",
        "compose-error",
        code,
        format!("{name} needs a default of type {target}, but {what} is {ty}"),
      ));
    }
    // The narrowed type when it holds the default too, else the expected.
    let output = if fits(output) { output } else { target };
    Ok(Composed {
      compiled: Some(default),
      output,
    })
  }

  fn instantiate(_: &Option<Operand>, _: &mut InstanceCtx) -> Result<()> {
    Ok(())
  }

  fn activate(
    default: &Option<Operand>,
    _: &mut (),
    ctx: &mut impl LeafCtx,
    input: &Var,
  ) -> Result<Flow> {
    if let Some(meter) = ctx.meter() {
      P::meter(input, meter)?;
    }
    // Shaped as `Pure`'s `apply`, so the admitted path compiles as it did.
    if P::admits(input) {
      Ok(input.clone())
    } else {
      not_admitted::<P>(default, ctx, input)
    }
    .map(Flow::Next)
  }
}

/// A narrowing shard's value of another type: the default, or the error.
/// Out of line, so the admitted path keeps its registers.
#[cold]
#[inline(never)]
fn not_admitted<P: Narrowing>(
  default: &Option<Operand>,
  ctx: &impl LeafCtx,
  input: &Var,
) -> Result<Var> {
  match default {
    Some(default) => Ok(default.get(ctx)),
    None => Err(P::reject(input)),
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn texts_are_the_numbers_the_standard_parser_finds() {
    for text in [
      "",
      "-",
      "+",
      "0",
      "-0",
      "+0",
      "00",
      "-00",
      "7",
      "-7",
      "+7",
      " 7",
      "7 ",
      "--7",
      "1.5",
      "-1.5",
      "1e3",
      "x",
      "7x",
      "-x",
      "٣",
      "inf",
      "NaN",
      "999999999999999",
      "-99999999999999",
      "9999999999999999",
      "900719925474099",
      "9007199254740993",
      "999999999999999999",
      "-999999999999999999",
      "1000000000000000000",
      "9223372036854775807",
      "-9223372036854775808",
      "9223372036854775808",
    ] {
      if let Some(n) = decimal(text) {
        assert_eq!(text.parse(), Ok(n), "{text:?}");
      }
      let same = |x: f64, y: f64| x.to_bits() == y.to_bits() || x.is_nan() && y.is_nan();
      match (float_of(text), text.trim().parse()) {
        (Some(x), Ok(y)) => assert!(same(x, y), "{text:?}: {x} and {y}"),
        (None, Err(_)) => {}
        (x, y) => panic!("{text:?}: {x:?} and {y:?}"),
      }
    }
    assert_eq!((decimal("-12"), decimal("12")), (Some(-12), Some(12)));
  }

  /// What a message says of a value is what its type prints, and makes no type.
  #[test]
  fn a_type_shown_is_the_type() {
    use crate::Type;
    let scalars = [
      Var::None,
      Var::Bool(true),
      Var::Int(1),
      Var::Float(1.5),
      Var::float2(1.0, 2.0),
      Var::float3(1.0, 2.0, 3.0),
      Var::float4(1.0, 2.0, 3.0, 4.0),
      Var::string("a"),
      Var::bytes(b"a"),
    ];
    let mut seed = 7u64;
    let mut below = |n: usize| {
      seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
      (seed >> 33) as usize % n
    };
    let mut values = scalars.to_vec();
    for i in 0..if cfg!(miri) { 40 } else { 600 } {
      let parts: Vec<Var> = (0..below(4))
        .map(|_| values[below(values.len())].clone())
        .collect();
      let keys = ["a", "b c", "z-1", "é"];
      values.push(match i % 3 {
        0 => Var::seq(parts),
        1 => Var::table(keys.into_iter().zip(parts)),
        _ => Var::table(keys.into_iter().rev().zip(parts)).into_struct_tables(),
      });
    }
    let mut whole = 0;
    for value in &values {
      let shown = type_shown(value);
      assert!(shown.chars().count() <= SHOWN + 20);
      if shown.contains('…') {
        continue;
      }
      whole += 1;
      assert_eq!(shown, value.type_of().to_string());
    }
    assert!(whole * 2 > values.len(), "{whole} of {}", values.len());
    let types = Type::registered();
    let large = Var::table((0..500).map(|i| (format!("never-seen-{i}"), Var::Int(i))));
    let shown = type_shown(&Var::seq(vec![large; 9]));
    assert!(
      shown.starts_with("[({never-seen-0: Int never-seen-1: Int"),
      "{shown}"
    );
    if !cfg!(miri) {
      let long = Var::table([("k".repeat(100_000), Var::Int(1))]);
      assert!(type_shown(&long).len() < 1000 && shown.len() < 1000);
    }
    // Other tests may make types meanwhile, but hardly five hundred keys.
    assert!(Type::registered() < types + 200);
  }

  #[test]
  fn characters_are_counted_alike_in_long_and_short_texts() {
    for part in ["a", "é", "日本", "a\u{10ffff}b", ""] {
      for n in 0..40 {
        let text = part.repeat(n);
        assert_eq!(characters(&text), text.chars().count() as i64);
      }
    }
  }
}
