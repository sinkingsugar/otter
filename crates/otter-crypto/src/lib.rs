//! Otter cryptography shards: `Hmac.Sha2-256`, `P256.PublicKey` and
//! `P256.SharedSecret` (ECDH), `AesGcm.Encrypt` and `AesGcm.Decrypt`,
//! `ConstantTime.Is` and `RandomBytes`. All leaf shards, native and wasm;
//! plain digests are otter-text's `Hash.*`.
//!
//! No algorithm is written here: each shard is a thin wrapper of a
//! RustCrypto crate, with these rules:
//!
//! - **A secret is never in a message.** Errors are fixed texts or say
//!   lengths; what a crate says about a key it could not read is dropped.
//! - **A key is given as a variable, never as a literal** ([`KEY`]), so none
//!   is part of a program, where the compose cache would keep it and a
//!   diagnostic would show its line.
//! - Keys are parsed at each activation and wiped after it (the crates'
//!   `ZeroizeOnDrop`), never kept in the state. The values a script holds
//!   (the PEM text, the shared secret) are ordinary values: they are not
//!   wiped, and `Log` prints them as any other.
//! - None of them runs at compose time, as no shard outside the core does,
//!   so no secret becomes a constant.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes128Gcm, Aes256Gcm, Nonce};
use hmac::Mac;
use otter_core::compose::ComposeCtx;
use otter_core::describe::{
  DefaultValue, Forms, InputDesc, OutputDesc, ParamDecl, Params, Requirement, ShardDesc, Targets,
  TypeName,
};
use otter_core::diagnostic::{Diagnostic, Phase};
use otter_core::instance::{InstanceCtx, LeafCtx};
use otter_core::shard::Flow;
use otter_core::shards::Operand;
use otter_core::shards::leaf::{LeafShard, leaf_type};
use otter_core::signature::{Effects, Lifetime};
use otter_core::{Args, Composed, Error, Result, ShardType, Type, Var, shard_doc};
use p256::elliptic_curve::sec1::ToSec1Point;
use subtle::ConstantTimeEq;

pub static HMAC_SHA2_256: ShardType = leaf_type::<HmacSha2_256>();
pub static P256_PUBLIC_KEY: ShardType = leaf_type::<P256PublicKey>();
pub static P256_SHARED_SECRET: ShardType = leaf_type::<P256SharedSecret>();
pub static AES_GCM_ENCRYPT: ShardType = leaf_type::<AesGcm<false>>();
pub static AES_GCM_DECRYPT: ShardType = leaf_type::<AesGcm<true>>();
pub static CONSTANT_TIME_IS: ShardType = leaf_type::<ConstantTimeIs>();
pub static RANDOM_BYTES: ShardType = leaf_type::<RandomBytes>();

/// Every shard type in this crate, for building a `otter_core::Catalog`.
pub static CATALOG: &[&ShardType] = &[
  &HMAC_SHA2_256,
  &P256_PUBLIC_KEY,
  &P256_SHARED_SECRET,
  &AES_GCM_ENCRYPT,
  &AES_GCM_DECRYPT,
  &CONSTANT_TIME_IS,
  &RANDOM_BYTES,
];

/// The most bytes one `RandomBytes` makes.
pub const MAX_RANDOM_BYTES: i64 = 65_536;

const BYTES: &[TypeName] = &[TypeName::Bytes];
const STRING: &[TypeName] = &[TypeName::String];
const DATA: &[TypeName] = &[TypeName::Bytes, TypeName::String];
/// How secrets are given.
const KEY: Forms = Forms::VARIABLE;

const fn desc(
  name: &'static str,
  summary: &'static str,
  help: &'static str,
  params: &'static [ParamDecl],
  input: InputDesc,
  output: TypeName,
) -> ShardDesc {
  ShardDesc {
    name,
    version: 1,
    summary,
    help,
    params: Params::Declared(params),
    input,
    output: OutputDesc::Fixed(output),
    targets: Targets::All,
    aliases: &[],
    effects: Effects::NONE,
    lifetime: Lifetime::Stateless,
  }
}

fn fail(shard: &str, why: &str) -> Error {
  Error::Activation(format!("{shard}: {why}"))
}

/// The bytes of a String or Bytes value (compose checked that it is one).
fn data(value: &Var) -> &[u8] {
  match value {
    Var::Bytes(b) => b,
    Var::String(s) => s.as_bytes(),
    // Not the value itself: it may be a secret.
    _ => unreachable!("checked at compose to be a String or Bytes"),
  }
}

fn operand(
  args: &Args,
  name: &str,
  shard: &'static str,
  ctx: &mut ComposeCtx<'_>,
) -> Result<Operand> {
  Operand::compose_arg(args, name, shard, ctx).map(|(operand, _)| operand)
}

macro_rules! no_state {
  ($compiled:ty) => {
    type State = ();
    fn instantiate(_: &$compiled, _: &mut InstanceCtx) -> Result<()> {
      Ok(())
    }
  };
}

// --- Hmac.Sha2-256 ---

static HMAC_PARAMS: &[ParamDecl] = &[ParamDecl::new(
  "key",
  shard_doc!(
    "The secret key: a variable holding Bytes, or a String (its UTF-8 bytes); any length."
  ),
  KEY,
  DATA,
  Requirement::Required,
)];

pub struct HmacSha2_256;
impl LeafShard for HmacSha2_256 {
  type Compiled = Operand;
  no_state!(Operand);
  const DESC: ShardDesc = desc(
    "Hmac.Sha2-256",
    shard_doc!("Outputs the HMAC-SHA-256 of a string's UTF-8 bytes or of a byte string."),
    shard_doc!(
      "32 bytes (RFC 2104, FIPS 198-1): proof that whoever made them had the key. Check a code you were sent with `ConstantTime.Is`, not `Is`."
    ),
    HMAC_PARAMS,
    InputDesc::Types(DATA),
    TypeName::Bytes,
  );
  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<Operand>> {
    Ok(Composed {
      compiled: operand(args, "key", Self::DESC.name, ctx)?,
      output: Type::bytes(),
    })
  }
  fn activate(key: &Operand, _: &mut (), ctx: &mut impl LeafCtx, input: &Var) -> Result<Flow> {
    let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(data(&key.get(ctx)))
      .expect("HMAC takes a key of any length");
    mac.update(data(input));
    Ok(Flow::Next(Var::bytes(&mac.finalize().into_bytes())))
  }
}

// --- P256.PublicKey, P256.SharedSecret ---

/// A P-256 private key from PEM. The error says nothing of the text.
fn private_key(shard: &str, pem: &str) -> Result<p256::SecretKey> {
  // The key's block, whatever stands around it: `openssl ecparam -genkey`
  // writes the curve's parameters before it.
  let block = |label: &str| {
    let end_line = format!("-----END {label}-----");
    let start = pem.find(&format!("-----BEGIN {label}-----"))?;
    let end = start + pem[start..].find(&end_line)? + end_line.len();
    Some(&pem[start..end])
  };
  let key = match (block("EC PRIVATE KEY"), block("PRIVATE KEY")) {
    (Some(sec1), _) => p256::SecretKey::from_sec1_pem(sec1).ok(),
    (_, Some(pkcs8)) => {
      use p256::pkcs8::DecodePrivateKey;
      p256::SecretKey::from_pkcs8_pem(pkcs8).ok()
    }
    _ => None,
  };
  key.ok_or_else(|| {
    fail(
      shard,
      "the key is not an unencrypted P-256 private key in PEM (`EC PRIVATE KEY` or `PRIVATE KEY`)",
    )
  })
}

pub struct P256PublicKey;
impl LeafShard for P256PublicKey {
  type Compiled = ();
  no_state!(());
  const DESC: ShardDesc = desc(
    "P256.PublicKey",
    shard_doc!("Outputs the public key of a P-256 private key in PEM."),
    shard_doc!(
      "The input is the PEM text of an unencrypted private key, SEC1 (`EC PRIVATE KEY`) or PKCS#8 (`PRIVATE KEY`). The output is the uncompressed point (SEC1): 65 bytes, `04`, then x and y, big-endian. P-256 is also called secp256r1 and prime256v1."
    ),
    &[],
    InputDesc::Types(STRING),
    TypeName::Bytes,
  );
  fn compose(_: &Args, _: &mut ComposeCtx<'_>) -> Result<Composed<()>> {
    Ok(Composed {
      compiled: (),
      output: Type::bytes(),
    })
  }
  fn activate(_: &(), _: &mut (), _: &mut impl LeafCtx, input: &Var) -> Result<Flow> {
    let key = private_key(Self::DESC.name, input.as_str().unwrap_or(""))?;
    let point = key.public_key().to_sec1_point(false);
    Ok(Flow::Next(Var::bytes(point.as_bytes())))
  }
}

static SHARED_SECRET_PARAMS: &[ParamDecl] = &[ParamDecl::new(
  "key",
  shard_doc!(
    "Your private key: a variable holding the PEM text of an unencrypted key, SEC1 (`EC PRIVATE KEY`) or PKCS#8 (`PRIVATE KEY`)."
  ),
  KEY,
  STRING,
  Requirement::Required,
)];

pub struct P256SharedSecret;
impl LeafShard for P256SharedSecret {
  type Compiled = Operand;
  no_state!(Operand);
  const DESC: ShardDesc = desc(
    "P256.SharedSecret",
    shard_doc!(
      "Outputs the secret a P-256 private key shares with the public key it is given (ECDH)."
    ),
    shard_doc!(
      "The input is the other side's public key, a SEC1 point: 65 bytes uncompressed (`04`, x, y) or 33 compressed. One that is not on the curve is an activation error. The output is the shared point's x, 32 bytes, big-endian (NIST SP 800-56A); it is not a key yet: derive one from it, as the protocol says (`Hash.Sha2-256`, `Hmac.Sha2-256`)."
    ),
    SHARED_SECRET_PARAMS,
    InputDesc::Types(BYTES),
    TypeName::Bytes,
  );
  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<Operand>> {
    Ok(Composed {
      compiled: operand(args, "key", Self::DESC.name, ctx)?,
      output: Type::bytes(),
    })
  }
  fn activate(key: &Operand, _: &mut (), ctx: &mut impl LeafCtx, input: &Var) -> Result<Flow> {
    // Uncompressed or compressed; no other form of SEC1.
    let public = match data(input) {
      point @ ([4, ..] | [2 | 3, ..]) => p256::PublicKey::from_sec1_bytes(point).ok(),
      _ => None,
    };
    let Some(public) = public else {
      return Err(fail(
        Self::DESC.name,
        "the input is not a point of P-256 (65 bytes uncompressed, or 33 compressed)",
      ));
    };
    let private = private_key(Self::DESC.name, key.get(ctx).as_str().unwrap_or(""))?;
    let secret = p256::ecdh::diffie_hellman(private.to_nonzero_scalar(), public.as_affine());
    Ok(Flow::Next(Var::bytes(secret.raw_secret_bytes())))
  }
}

// --- AesGcm.Encrypt, AesGcm.Decrypt ---

/// Bytes of a nonce.
const NONCE: usize = 12;

static AES_GCM_PARAMS: &[ParamDecl] = &[
  ParamDecl::new(
    "key",
    shard_doc!("The secret key: a variable holding 16 bytes (AES-128) or 32 (AES-256)."),
    KEY,
    BYTES,
    Requirement::Required,
  ),
  ParamDecl::new(
    "nonce",
    shard_doc!(
      "12 bytes, in a variable: never twice with one key to encrypt (`RandomBytes(12)` makes one); to decrypt, the one it was encrypted with."
    ),
    Forms::VARIABLE,
    BYTES,
    Requirement::Required,
  ),
  ParamDecl::new(
    "aad",
    shard_doc!(
      "Associated data, authenticated but not encrypted: Bytes or a String. It is not in the output; both sides give the same."
    ),
    Forms::LITERAL.or(Forms::VARIABLE),
    DATA,
    Requirement::Default(DefaultValue::Str("")),
  ),
];

pub struct AesGcmCompiled {
  key: Operand,
  nonce: Operand,
  aad: Operand,
}

pub struct AesGcm<const DECRYPT: bool>;
impl<const DECRYPT: bool> LeafShard for AesGcm<DECRYPT> {
  type Compiled = AesGcmCompiled;
  no_state!(AesGcmCompiled);
  const DESC: ShardDesc = if DECRYPT {
    desc(
      "AesGcm.Decrypt",
      shard_doc!("Decrypts and authenticates a byte string with AES-GCM."),
      shard_doc!(
        "The input is what `AesGcm.Encrypt` outputs: the ciphertext followed by its 16-byte tag. If anything differs (the key, the nonce, the associated data, a bit of the input) it is an activation error, and nothing is output."
      ),
      AES_GCM_PARAMS,
      InputDesc::Types(BYTES),
      TypeName::Bytes,
    )
  } else {
    desc(
      "AesGcm.Encrypt",
      shard_doc!(
        "Encrypts and authenticates a string's UTF-8 bytes or a byte string with AES-GCM."
      ),
      shard_doc!(
        "The output is the ciphertext, as long as the input, followed by the 16-byte tag (`Slice(to: -16)` and `Slice(from: -16)` take them apart). The nonce is not in it: send it along. A nonce used twice with one key breaks both messages and the key's authentication."
      ),
      AES_GCM_PARAMS,
      InputDesc::Types(DATA),
      TypeName::Bytes,
    )
  };
  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<AesGcmCompiled>> {
    let shard = Self::DESC.name;
    Ok(Composed {
      compiled: AesGcmCompiled {
        key: operand(args, "key", shard, ctx)?,
        nonce: operand(args, "nonce", shard, ctx)?,
        aad: operand(args, "aad", shard, ctx)?,
      },
      output: Type::bytes(),
    })
  }
  fn activate(c: &AesGcmCompiled, _: &mut (), ctx: &mut impl LeafCtx, input: &Var) -> Result<Flow> {
    let shard = Self::DESC.name;
    let (key, nonce, aad) = (c.key.get(ctx), c.nonce.get(ctx), c.aad.get(ctx));
    let (key, nonce) = (data(&key), data(&nonce));
    let Ok(nonce) = <&[u8; NONCE]>::try_from(nonce) else {
      let why = format!("the nonce must be {NONCE} bytes, got {}", nonce.len());
      return Err(fail(shard, &why));
    };
    let payload = Payload {
      msg: data(input),
      aad: data(&aad),
    };
    let out = match key.len() {
      16 => run::<Aes128Gcm, DECRYPT>(key, nonce, payload),
      32 => run::<Aes256Gcm, DECRYPT>(key, nonce, payload),
      n => {
        return Err(fail(
          shard,
          &format!("the key must be 16 or 32 bytes, got {n}"),
        ));
      }
    };
    out
      .map(|bytes| Flow::Next(Var::bytes(&bytes)))
      .ok_or_else(|| {
        fail(
          shard,
          match DECRYPT {
            true => {
              "not authentic: the key, nonce or associated data differ, or the input was changed"
            }
            false => "the input is too long",
          },
        )
      })
  }
}

fn run<C, const DECRYPT: bool>(
  key: &[u8],
  nonce: &[u8; NONCE],
  payload: Payload<'_, '_>,
) -> Option<Vec<u8>>
where
  C: KeyInit + Aead<NonceSize = aes_gcm::aead::consts::U12>,
{
  let cipher = C::new_from_slice(key).ok()?;
  let nonce = Nonce::from(*nonce);
  match DECRYPT {
    true => cipher.decrypt(&nonce, payload).ok(),
    false => cipher.encrypt(&nonce, payload).ok(),
  }
}

// --- ConstantTime.Is ---

static CONSTANT_TIME_PARAMS: &[ParamDecl] = &[ParamDecl::new(
  "operand",
  shard_doc!("What to compare with: a variable holding Bytes or a String."),
  KEY,
  DATA,
  Requirement::Required,
)];

pub struct ConstantTimeIs;
impl LeafShard for ConstantTimeIs {
  type Compiled = Operand;
  no_state!(Operand);
  const DESC: ShardDesc = desc(
    "ConstantTime.Is",
    shard_doc!(
      "Outputs whether two byte strings are equal, in a time that does not say where they differ."
    ),
    shard_doc!(
      "For authentication codes and tokens, where `Is`, which stops at the first difference, lets a sender guess them byte by byte. Strings are compared by their UTF-8 bytes. Different lengths are unequal, and that is not hidden."
    ),
    CONSTANT_TIME_PARAMS,
    InputDesc::Types(DATA),
    TypeName::Bool,
  );
  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<Operand>> {
    Ok(Composed {
      compiled: operand(args, "operand", Self::DESC.name, ctx)?,
      output: Type::bool(),
    })
  }
  fn activate(other: &Operand, _: &mut (), ctx: &mut impl LeafCtx, input: &Var) -> Result<Flow> {
    let equal = data(input).ct_eq(data(&other.get(ctx)));
    Ok(Flow::Next(Var::Bool(equal.into())))
  }
}

// --- RandomBytes ---

static RANDOM_PARAMS: &[ParamDecl] = &[ParamDecl::new(
  "size",
  shard_doc!("How many bytes: 1 to 65536."),
  Forms::LITERAL,
  &[TypeName::Int],
  Requirement::Required,
)];

pub struct RandomBytes;
impl LeafShard for RandomBytes {
  type Compiled = usize;
  no_state!(usize);
  const DESC: ShardDesc = ShardDesc {
    effects: Effects {
      random: true,
      ..Effects::NONE
    },
    ..desc(
      "RandomBytes",
      shard_doc!("Outputs new random bytes, fit for keys and nonces."),
      shard_doc!("From the operating system's secure generator, new at every activation."),
      RANDOM_PARAMS,
      InputDesc::Ignored,
      TypeName::Bytes,
    )
  };
  fn compose(args: &Args, _: &mut ComposeCtx<'_>) -> Result<Composed<usize>> {
    let size = args.int("size").expect("decoded size");
    if !(1..=MAX_RANDOM_BYTES).contains(&size) {
      return Err(Error::Diagnostic(Box::new(
        Diagnostic::new(
          Phase::Compose,
          "compose-error",
          "invalid-argument-value",
          format!("size must be from 1 to {MAX_RANDOM_BYTES}, got {size}"),
        )
        .shard(Self::DESC.name)
        .param("size", Some(args.param_index("size"))),
      )));
    }
    Ok(Composed {
      compiled: size as usize,
      output: Type::bytes(),
    })
  }
  fn activate(size: &usize, _: &mut (), _: &mut impl LeafCtx, _: &Var) -> Result<Flow> {
    let mut bytes = vec![0u8; *size];
    getrandom::fill(&mut bytes).map_err(|e| {
      fail(
        Self::DESC.name,
        &format!("no random bytes from the system: {e}"),
      )
    })?;
    Ok(Flow::Next(Var::bytes(&bytes)))
  }
}
