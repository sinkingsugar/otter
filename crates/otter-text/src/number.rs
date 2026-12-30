//! Numbers as bytes of a fixed width: `NumberToBytes` and `BytesToNumber`,
//! new in 2.0, for the binary formats and protocols `ToLEB128` and
//! `IntsToBytes` do not cover.
//!
//! They need nothing outside the core, and would sit beside `ToLEB128`
//! there; but the core's list is searched for every node compose builds, so
//! a shard more in it costs every reload an instruction or so
//! (`bench/instructions`), and firmware its flash. Here they cost only who
//! uses them.

use otter_core::compose::ComposeCtx;
use otter_core::describe::{
  Forms, InputDesc, OutputDesc, ParamDecl, Params, Requirement, ShardDesc, Targets, TypeName,
};
use otter_core::diagnostic::{Diagnostic, Phase};
use otter_core::instance::{InstanceCtx, LeafCtx};
use otter_core::shard::Flow;
use otter_core::shards::leaf::{LeafShard, leaf_type};
use otter_core::signature::{Effects, Lifetime};
use otter_core::{Args, Composed, Error, Result, ShardType, Type, Var, shard_doc};

pub static NUMBER_TO_BYTES: ShardType = leaf_type::<NumberToBytes>();
pub static BYTES_TO_NUMBER: ShardType = leaf_type::<BytesToNumber>();

const fn desc(
  name: &'static str,
  summary: &'static str,
  help: &'static str,
  params: &'static [ParamDecl],
  input: InputDesc,
  output: OutputDesc,
) -> ShardDesc {
  ShardDesc {
    name,
    version: 1,
    summary,
    help,
    params: Params::Declared(params),
    input,
    output,
    targets: Targets::All,
    aliases: &[],
    effects: Effects::NONE,
    lifetime: Lifetime::Stateless,
  }
}

/// A number's fixed-width form: `u32be` is an unsigned 32-bit big-endian
/// integer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NumberFormat {
  kind: NumberKind,
  bytes: usize,
  little: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum NumberKind {
  Unsigned,
  Signed,
  Float,
}

impl NumberFormat {
  fn parse(text: &str) -> Option<NumberFormat> {
    let mut chars = text.chars();
    let kind = match chars.next()? {
      'u' => NumberKind::Unsigned,
      'i' => NumberKind::Signed,
      'f' => NumberKind::Float,
      _ => return None,
    };
    let rest = chars.as_str();
    // One byte has no order to name.
    if rest == "8" && kind != NumberKind::Float {
      return Some(NumberFormat {
        kind,
        bytes: 1,
        little: false,
      });
    }
    let (bits, little) = match rest.strip_suffix("le") {
      Some(bits) => (bits, true),
      None => (rest.strip_suffix("be")?, false),
    };
    let bytes = match bits {
      "16" if kind != NumberKind::Float => 2,
      "32" => 4,
      "64" => 8,
      _ => return None,
    };
    Some(NumberFormat {
      kind,
      bytes,
      little,
    })
  }

  /// The low bytes of `bits`, in this format's order.
  fn write(self, bits: u64) -> Var {
    let all = bits.to_be_bytes();
    let mut out = [0u8; 8];
    let out = &mut out[..self.bytes];
    out.copy_from_slice(&all[8 - self.bytes..]);
    if self.little {
      out.reverse();
    }
    Var::bytes(out)
  }

  fn encode(self, input: &Var) -> std::result::Result<Var, String> {
    let bits = 8 * self.bytes as u32;
    match (self.kind, input) {
      (NumberKind::Float, Var::Int(_) | Var::Float(_)) => {
        let f = match input {
          Var::Int(i) => *i as f64,
          Var::Float(f) => *f,
          _ => unreachable!("matched above"),
        };
        if bits == 64 {
          return Ok(self.write(f.to_bits()));
        }
        let narrow = f as f32;
        if narrow.is_infinite() && f.is_finite() {
          return Err(format!("{f} does not fit in 32 bits"));
        }
        Ok(self.write(u64::from(narrow.to_bits())))
      }
      (kind, Var::Int(i)) => {
        let fits = match kind {
          NumberKind::Signed => bits == 64 || (*i >> (bits - 1)) == (*i >> 63),
          _ => *i >= 0 && (bits == 64 || *i >> bits == 0),
        };
        if !fits {
          let kind = match kind {
            NumberKind::Signed => "a signed",
            _ => "an unsigned",
          };
          return Err(format!("{i} does not fit in {kind} {bits}-bit integer"));
        }
        Ok(self.write(*i as u64))
      }
      _ => Err("input type mismatch".into()),
    }
  }

  fn decode(self, input: &[u8]) -> std::result::Result<Var, String> {
    if input.len() != self.bytes {
      return Err(format!(
        "expected {} bytes, got {}",
        self.bytes,
        input.len()
      ));
    }
    let add = |bits: u64, b: &u8| bits << 8 | u64::from(*b);
    let bits = match self.little {
      true => input.iter().rev().fold(0, add),
      false => input.iter().fold(0, add),
    };
    let unused = 64 - 8 * self.bytes as u32;
    match self.kind {
      NumberKind::Float if self.bytes == 4 => {
        Ok(Var::Float(f64::from(f32::from_bits(bits as u32))))
      }
      NumberKind::Float => Ok(Var::Float(f64::from_bits(bits))),
      NumberKind::Signed => Ok(Var::Int((bits << unused) as i64 >> unused)),
      NumberKind::Unsigned => i64::try_from(bits)
        .map(Var::Int)
        .map_err(|_| "the value does not fit in an Int".into()),
    }
  }
}

static NUMBER_FORMAT_PARAMS: &[ParamDecl] = &[ParamDecl::new(
  "format",
  shard_doc!(
    "How the number is written: `u` (unsigned), `i` (signed, two's complement) or `f` (IEEE 754), its bits, and `be` (big-endian, network order) or `le` (little-endian). One of `u8`, `i8`, `u16be`, `u16le`, `i16be`, `i16le`, `u32be`, `u32le`, `i32be`, `i32le`, `u64be`, `u64le`, `i64be`, `i64le`, `f32be`, `f32le`, `f64be`, `f64le`."
  ),
  Forms::LITERAL,
  &[TypeName::String],
  Requirement::Required,
)];

fn number_format(args: &Args, shard: &'static str) -> Result<NumberFormat> {
  let text = args.string("format").expect("decoded format");
  NumberFormat::parse(text).ok_or_else(|| {
    Error::Diagnostic(Box::new(
      Diagnostic::new(
        Phase::Compose,
        "compose-error",
        "invalid-argument-value",
        format!(
          "format must be `u8`, `i8`, or u, i or f, the bits (16, 32 or 64; f has no 16) and `be` or `le`, as in `u32be`; got {text:?}"
        ),
      )
      .shard(shard)
      .param("format", Some(args.param_index("format"))),
    ))
  })
}

fn fail(shard: &str, why: &str) -> Error {
  Error::Activation(format!("{shard}: {why}"))
}

pub struct NumberToBytes;
impl LeafShard for NumberToBytes {
  type Compiled = NumberFormat;
  type State = ();
  const DESC: ShardDesc = desc(
    "NumberToBytes",
    shard_doc!("Writes a number as bytes of a fixed width."),
    shard_doc!(
      "`100 | NumberToBytes(\"u32be\")` is the bytes 00 00 00 64. An Int that does not fit the format is an activation error, never cut; a Float needs an `f` format (`Math.Round | ToInt` first for the others), and `f32` rounds it to the nearest value 32 bits have. An Int in an `f` format is written as that number."
    ),
    NUMBER_FORMAT_PARAMS,
    InputDesc::Types(&[TypeName::Int, TypeName::Float]),
    OutputDesc::Fixed(TypeName::Bytes),
  );
  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<NumberFormat>> {
    let format = number_format(args, Self::DESC.name)?;
    // The description admits both; an integer format takes no Float.
    if format.kind != NumberKind::Float && ctx.input() != Type::int() {
      return Err(Error::Diagnostic(Box::new(
        Diagnostic::new(
          Phase::Compose,
          "compose-error",
          "input-type-mismatch",
          format!(
            "{} writes an Int in an integer format, got {}; round it first (`Math.Round | ToInt`), or use an `f` format",
            Self::DESC.name,
            ctx.input()
          ),
        )
        .shard(Self::DESC.name),
      )));
    }
    Ok(Composed {
      compiled: format,
      output: Type::bytes(),
    })
  }
  fn instantiate(_: &NumberFormat, _: &mut InstanceCtx) -> Result<()> {
    Ok(())
  }
  fn activate(
    format: &NumberFormat,
    _: &mut (),
    _: &mut impl LeafCtx,
    input: &Var,
  ) -> Result<Flow> {
    let out = format.encode(input);
    out.map(Flow::Next).map_err(|e| fail(Self::DESC.name, &e))
  }
}

pub struct BytesToNumber;
impl LeafShard for BytesToNumber {
  type Compiled = NumberFormat;
  type State = ();
  const DESC: ShardDesc = desc(
    "BytesToNumber",
    shard_doc!("Reads a number from bytes of a fixed width."),
    shard_doc!(
      "The opposite of `NumberToBytes`: an Int, or a Float for an `f` format. The byte string must be exactly the format's width (`Slice` takes a part of one); a `u64` past the largest Int is an activation error."
    ),
    NUMBER_FORMAT_PARAMS,
    InputDesc::Types(&[TypeName::Bytes]),
    OutputDesc::Dynamic(shard_doc!("Int, or Float for an `f` format")),
  );
  fn compose(args: &Args, _: &mut ComposeCtx<'_>) -> Result<Composed<NumberFormat>> {
    let format = number_format(args, Self::DESC.name)?;
    Ok(Composed {
      compiled: format,
      output: match format.kind {
        NumberKind::Float => Type::float(),
        _ => Type::int(),
      },
    })
  }
  fn instantiate(_: &NumberFormat, _: &mut InstanceCtx) -> Result<()> {
    Ok(())
  }
  fn activate(
    format: &NumberFormat,
    _: &mut (),
    _: &mut impl LeafCtx,
    input: &Var,
  ) -> Result<Flow> {
    let out = format.decode(input.as_bytes().unwrap_or(&[]));
    out.map(Flow::Next).map_err(|e| fail(Self::DESC.name, &e))
  }
}
