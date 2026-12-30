//! otter-crypto acceptance: Otter scripts against published vectors (RFC
//! 4231, Wycheproof, NIST's GCM test cases by way of it), and the worked
//! examples of a protocol that uses all of the shards.

use std::collections::HashMap;

use otter_core::diagnostic::Diagnostic;
use otter_core::{Catalog, Outcome, Var};
use otter_lang::{MemoryFiles, Program, Source};

fn catalog() -> Catalog {
  Catalog::new(&[
    otter_core::shards::CATALOG,
    otter_text::CATALOG,
    otter_crypto::CATALOG,
  ])
  .unwrap()
}

/// What a top-level program ends with: its value, or its error's text.
fn outcome(text: &str, given: &[(&str, &str)]) -> Result<Var, String> {
  let mut files = MemoryFiles::new();
  files.insert(
    "protobuf.otr",
    include_bytes!("../../../examples/lib/protobuf.otr"),
  );
  let given: HashMap<String, String> = given
    .iter()
    .map(|(name, value)| (name.to_string(), value.to_string()))
    .collect();
  let program = match Program::load_with(Source::new("t.otr", text), &catalog(), &given, &files) {
    Ok(p) => p,
    Err((_, d)) => panic!("load failed: {d:?}"),
  };
  let report = program
    .run()
    .unwrap_or_else(|d| panic!("run failed: {d:?}"));
  match report.outcomes.into_iter().next() {
    Some((_, Some(Outcome::Completed(v)))) => Ok(v),
    Some((_, Some(Outcome::Failed(e)))) => Err(e.to_string()),
    other => panic!("expected an outcome, got {other:?}"),
  }
}

fn value(text: &str) -> Var {
  outcome(text, &[]).unwrap_or_else(|e| panic!("failed: {e}"))
}

fn failure(text: &str) -> String {
  outcome(text, &[]).expect_err("expected a failure")
}

/// The diagnostics of a program that must not compose.
fn errors(text: &str) -> Vec<Diagnostic> {
  let report = otter_lang::check(Source::new("t.otr", text), &catalog(), &HashMap::new());
  assert!(!report.ok(), "expected errors");
  report.diagnostics
}

fn hex(bytes: &[u8]) -> String {
  bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The cases of a vector file, in columns; `-` is empty.
fn cases(text: &'static str) -> impl Iterator<Item = Vec<&'static str>> {
  let lines = text.lines().filter(|line| !line.starts_with('#'));
  lines.map(|line| {
    let columns = line.split(' ');
    columns.map(|c| if c == "-" { "" } else { c }).collect()
  })
}

/// Runs `action`, which reads the columns of a case as the sequence `c`, over
/// all the cases, given as text: what it outputs for each, `failed` for an
/// activation error.
fn over(cases: &[Vec<&str>], action: &str) -> Vec<String> {
  let given = cases.iter().map(|c| c.join(" ")).collect::<Vec<_>>();
  let script = format!(
    r#"@cases | String.Split("\n") | Map({{
  String.Split(" ") = c
  Maybe({{ {action} }} {{"failed"}} silent: true)
}})"#
  );
  let out = outcome(&script, &[("cases", &given.join("\n"))]).unwrap();
  let out = out.as_seq().unwrap().iter();
  out.map(|v| v.as_str().unwrap().to_owned()).collect()
}

/// A SEC1 private key in PEM: RFC 5915's structure around the 32 bytes.
fn pem(private: &str) -> String {
  let der = format!("30310201010420{private}a00a06082a8648ce3d030107");
  let body = value(&format!(r#""{der}" | HexToBytes | ToBase64"#));
  let body = body.as_str().unwrap().as_bytes();
  let lines = body
    .chunks(64)
    .map(|l| std::str::from_utf8(l).unwrap())
    .collect::<Vec<_>>();
  format!(
    "-----BEGIN EC PRIVATE KEY-----\n{}\n-----END EC PRIVATE KEY-----\n",
    lines.join("\n")
  )
}

// --- the catalog; also run with the `docs` feature off ---

#[test]
fn every_shard_is_described_and_joins_the_core_catalog() {
  let catalog = catalog();
  let index = catalog.index_json();
  for ty in otter_crypto::CATALOG {
    let name = ty.desc.name;
    assert!(index.contains(&format!("\"name\":\"{name}\"")), "{name}");
    let json = catalog.describe_json(name).unwrap();
    assert!(json.contains("\"targets\":\"all\""), "{json}");
    let random = name == "RandomBytes";
    assert!(
      json.contains(&format!(
        "\"effects\":{{\"suspends\":false,\"io\":false,\"time\":false,\"random\":{random},\"unknown\":false}}"
      )),
      "{json}"
    );
  }
}

/// A key is never part of a program: every `key` takes variables only.
#[test]
fn keys_are_given_as_variables() {
  use otter_core::describe::{Forms, Params};
  let mut keys = 0;
  for ty in otter_crypto::CATALOG {
    let Params::Declared(params) = ty.desc.params else {
      panic!("{} declares no parameters", ty.desc.name);
    };
    for p in params.iter().filter(|p| p.name == "key") {
      assert_eq!(p.forms, Forms::VARIABLE, "{}", ty.desc.name);
      keys += 1;
    }
  }
  assert_eq!(keys, 4);
}

// --- HMAC ---

/// RFC 4231 §4: every case (the fifth's code is cut to 128 bits there).
#[test]
fn hmac_sha256_gives_rfc_4231s_codes() {
  let long = "aa".repeat(131);
  let cases = [
    (
      "0b".repeat(20),
      hex(b"Hi There"),
      "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7",
    ),
    (
      hex(b"Jefe"),
      hex(b"what do ya want for nothing?"),
      "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843",
    ),
    (
      "aa".repeat(20),
      "dd".repeat(50),
      "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe",
    ),
    (
      "0102030405060708090a0b0c0d0e0f10111213141516171819".into(),
      "cd".repeat(50),
      "82558a389a443c0ea4cc819899f2083a85f0faa3e578f8077a2e3ff46729665b",
    ),
    (
      "0c".repeat(20),
      hex(b"Test With Truncation"),
      "a3b6167473100ee06e0c796c2955552b",
    ),
    (
      long.clone(),
      hex(b"Test Using Larger Than Block-Size Key - Hash Key First"),
      "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54",
    ),
    (
      long,
      hex(
        b"This is a test using a larger than block-size key and a larger than block-size data. The key needs to be hashed before being used by the HMAC algorithm.",
      ),
      "9b09ffa71b942fcb27635fbcd5b0e944bfdc63644f0713938a7f51535c3a35e2",
    ),
  ];
  let columns: Vec<Vec<&str>> = cases.iter().map(|(k, d, _)| vec![&k[..], &d[..]]).collect();
  let out = over(
    &columns,
    "c.0 | HexToBytes = key  c.1 | HexToBytes | Hmac.Sha2-256(key: key) | ToHex",
  );
  for (got, (.., expected)) in out.iter().zip(&cases) {
    assert_eq!(got.len(), 64);
    assert!(got.starts_with(expected), "{got}, not {expected}");
  }
  // A String is its UTF-8 bytes, as key and as input.
  let v =
    value(r#""Jefe" = key  "what do ya want for nothing?" | Hmac.Sha2-256(key: key) | ToHex"#);
  assert_eq!(v.as_str(), Some(cases[1].2));
}

// --- P-256 ---

#[test]
fn shared_secrets_are_wycheproofs() {
  let cases: Vec<_> = cases(include_str!("vectors/ecdh_secp256r1.txt")).collect();
  assert_eq!(cases.len(), 355);
  let columns: Vec<Vec<&str>> = cases.iter().map(|c| vec![c[2], c[3]]).collect();
  let out = over(
    &columns,
    r#"
  ["30310201010420" c.0 "a00a06082a8648ce3d030107"] | String.Join | HexToBytes | ToBase64 = der
  f"-----BEGIN EC PRIVATE KEY-----\n{der | Slice(to: 64)}\n{der | Slice(from: 64)}\n-----END EC PRIVATE KEY-----\n" = key
  c.1 | HexToBytes | P256.SharedSecret(key: key) | ToHex"#,
  );
  for (got, c) in out.iter().zip(&cases) {
    // Points off the curve or at infinity, malformed, or of another length.
    // The one `acceptable` is a compressed point, which is accepted.
    let expected = if c[1] == "invalid" { "failed" } else { c[4] };
    assert_eq!(got, expected, "case {} ({})", c[0], c[1]);
  }
}

const SCALAR: &str = "2538cdc29a97c19c1e99a637d6cf4f8c970c118b56ede1e6323e6d162c4b30db";
const PUBLIC: &str = "04b2b6bc68c2da0665ce656815594996c62394edd8bea905fe781a754fe6a845a714330902f225e9269d466e05b349981fda9d85cc23c6fb444aa73b629105dc6e";

/// The public key of the PEM text, as hex.
fn public(pem: &str) -> Result<String, String> {
  outcome("@pem | P256.PublicKey | ToHex", &[("pem", pem)]).map(|v| v.as_str().unwrap().to_owned())
}

#[test]
fn private_keys_are_read_from_sec1_and_pkcs8_pem() {
  let sec1 = pem(SCALAR);
  assert_eq!(public(&sec1).as_deref(), Ok(PUBLIC));
  assert_eq!(public(&sec1.replace('\n', "\r\n")).as_deref(), Ok(PUBLIC));
  // As `openssl ecparam -genkey` writes it: the curve first.
  let with_curve =
    format!("-----BEGIN EC PARAMETERS-----\nBggqhkjOPQMBBw==\n-----END EC PARAMETERS-----\n{sec1}");
  assert_eq!(public(&with_curve).as_deref(), Ok(PUBLIC));
  // `openssl pkcs8 -topk8 -nocrypt` of the same key.
  let pkcs8 = "-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgJTjNwpqXwZwemaY3
1s9PjJcMEYtW7eHmMj5tFixLMNuhRANCAASytrxowtoGZc5laBVZSZbGI5Tt2L6p
Bf54GnVP5qhFpxQzCQLyJekmnUZuBbNJmB/anYXMI8b7REqnO2KRBdxu
-----END PRIVATE KEY-----
";
  assert_eq!(public(pkcs8).as_deref(), Ok(PUBLIC));
}

/// What is said of a key that cannot be read is the same for all, and holds
/// nothing of it.
#[test]
fn errors_say_nothing_of_a_secret() {
  let good = pem(SCALAR);
  let body = good.lines().nth(1).unwrap().to_owned();
  let zero = pem(&"00".repeat(32));
  // The group's order, which is no private key.
  let order = pem("ffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632551");
  let secp256k1 = {
    let der = format!("302e0201010420{SCALAR}a00706052b8104000a");
    let body = value(&format!(r#""{der}" | HexToBytes | ToBase64"#));
    format!(
      "-----BEGIN EC PRIVATE KEY-----\n{}\n-----END EC PRIVATE KEY-----\n",
      body.as_str().unwrap()
    )
  };
  let bad = [
    "",
    "secret",
    &good.replace("AwEH", "!wEH"),
    &good.replace("-----END EC PRIVATE KEY-----", ""),
    &good.replace("EC PRIVATE KEY", "ENCRYPTED PRIVATE KEY"),
    &good.replace("EC PRIVATE KEY", "PRIVATE KEY"),
    &good.replace(&body, &body[..40]),
    &zero,
    &order,
    &secp256k1,
  ];
  for text in bad {
    let said =
      "the key is not an unencrypted P-256 private key in PEM (`EC PRIVATE KEY` or `PRIVATE KEY`)";
    let e = public(text).unwrap_err();
    assert_eq!(e, format!("activation error: P256.PublicKey: {said}"));
    let e = outcome(
      &format!(r#"@pem = key  "{PUBLIC}" | HexToBytes | P256.SharedSecret(key: key)"#),
      &[("pem", text)],
    )
    .unwrap_err();
    assert_eq!(e, format!("activation error: P256.SharedSecret: {said}"));
  }
  // Keys and codes of the wrong length: the length alone.
  let e = failure(
    r#""5ec2e7" | HexToBytes = key  RandomBytes(12) = nonce  "x" | AesGcm.Encrypt(key: key nonce: nonce)"#,
  );
  assert_eq!(
    e,
    "activation error: AesGcm.Encrypt: the key must be 16 or 32 bytes, got 3"
  );
  // A key written into the program is refused, without repeating it.
  for script in [
    r#""x" | Hmac.Sha2-256(key: "s3cret")"#,
    r#""x" | StringToBytes | P256.SharedSecret(key: "s3cret")"#,
    r#"RandomBytes(12) = n  "x" | AesGcm.Encrypt(key: "s3cret" nonce: n)"#,
    r#""x" | ConstantTime.Is("s3cret")"#,
  ] {
    let d = errors(script);
    assert!(!format!("{d:?}").contains("s3cret"), "{d:?}");
  }
}

// --- AES-GCM ---

#[test]
fn aes_gcm_gives_wycheproofs_answers() {
  let cases: Vec<_> = cases(include_str!("vectors/aes_gcm.txt")).collect();
  assert!(cases.len() > 100, "{}", cases.len());
  let columns: Vec<Vec<&str>> = cases.iter().map(|c| c[2..].to_vec()).collect();
  let given = "c.0 | HexToBytes = key  c.1 | HexToBytes = nonce  c.2 | HexToBytes = aad";
  let opened = over(
    &columns,
    &format!("{given}  c.4 | HexToBytes | AesGcm.Decrypt(key: key nonce: nonce aad: aad) | ToHex"),
  );
  let sealed = over(
    &columns,
    &format!("{given}  c.3 | HexToBytes | AesGcm.Encrypt(key: key nonce: nonce aad: aad) | ToHex"),
  );
  for ((c, opened), sealed) in cases.iter().zip(&opened).zip(&sealed) {
    if c[1] == "valid" {
      assert_eq!((&opened[..], &sealed[..]), (c[5], c[6]), "case {}", c[0]);
    } else {
      assert_eq!(opened, "failed", "case {}", c[0]);
      assert_ne!(sealed, c[6], "case {}", c[0]);
    }
  }
}

#[test]
fn aes_gcm_refuses_what_is_not_authentic() {
  let script = |open: &str| {
    format!(
      r#"
RandomBytes(32) = key
RandomBytes(32) = other-key
RandomBytes(12) = nonce
RandomBytes(12) = other-nonce
"attack at dawn" | AesGcm.Encrypt(key: key nonce: nonce aad: "to: b") = sealed
{open} | BytesToString"#
    )
  };
  let opened = value(&script(
    r#"sealed | AesGcm.Decrypt(key: key nonce: nonce aad: "to: b")"#,
  ));
  assert_eq!(opened.as_str(), Some("attack at dawn"));
  for open in [
    r#"sealed | AesGcm.Decrypt(key: other-key nonce: nonce aad: "to: b")"#,
    r#"sealed | AesGcm.Decrypt(key: key nonce: other-nonce aad: "to: b")"#,
    "sealed | AesGcm.Decrypt(key: key nonce: nonce)",
    r#"sealed | Slice(to: -1) | AesGcm.Decrypt(key: key nonce: nonce aad: "to: b")"#,
    r#"sealed | Slice(to: 3) | AesGcm.Decrypt(key: key nonce: nonce aad: "to: b")"#,
  ] {
    assert_eq!(
      failure(&script(open)),
      "activation error: AesGcm.Decrypt: not authentic: the key, nonce or associated data differ, or the input was changed",
      "{open}"
    );
  }
  assert!(
    failure(&script("sealed | AesGcm.Decrypt(key: key nonce: key)"))
      .contains("the nonce must be 12 bytes, got 32")
  );
}

// --- the others ---

#[test]
fn constant_time_is_compares_bytes() {
  let v = value(
    r#"
"abc" = text
"abc" | StringToBytes = bytes
"" = empty
[
  ("abc" | ConstantTime.Is(text)) ("abc" | ConstantTime.Is(bytes)) (bytes | ConstantTime.Is(text))
  ("abd" | ConstantTime.Is(text)) ("ab" | ConstantTime.Is(text)) ("abcd" | ConstantTime.Is(text))
  ("" | ConstantTime.Is(empty)) ("" | ConstantTime.Is(text))
]"#,
  );
  assert_eq!(
    v.to_string(),
    "[true true true false false false true false]"
  );
}

#[test]
fn random_bytes_are_new_each_time() {
  let v = value("[] | Var(xs)  Repeat({RandomBytes(16) | Push(xs)} times: 50)  xs");
  let mut seen: Vec<&[u8]> = v
    .as_seq()
    .unwrap()
    .iter()
    .map(|b| b.as_bytes().unwrap())
    .collect();
  assert!(seen.iter().all(|b| b.len() == 16));
  seen.sort_unstable();
  seen.dedup();
  assert_eq!(seen.len(), 50);
  for size in ["0", "-1", "65537"] {
    assert_eq!(
      errors(&format!("RandomBytes({size})"))[0].code,
      "invalid-argument-value"
    );
  }
}

// --- the protobuf library (examples/lib/protobuf.otr) ---

#[test]
fn the_protobuf_library_writes_and_reads_messages() {
  let v = value(
    r#"
@include("protobuf.otr")
[("Ada" | PbString(1)) (300 | PbVarint(2)) (7 | PbFixed32(3)) (21.5 | PbFloat(4))
 (5 | PbVarint(2)) ([(1 | PbVarint(1))] | Bytes.Join | PbBytes(6))] | Bytes.Join = message
message | PbFields = m
// -1 as an int32: ten bytes.
"20ffffffffffffffffff01" | HexToBytes | PbFields | PbGetInt(4) = negative
[
  (message | ToHex)
  (m | PbGetString(1)) (m | PbGetInt(2)) (m | PbGetFixed32(3)) (m | PbGetFloat(4))
  (m | PbGetBytes(6) | PbFields | PbGetInt(1))
  negative
  (m | PbHas(3)) (m | PbHas(9))
  (m | PbGetInt(9)) (m | PbGetString(9)) (m | PbGetFixed32(9)) (m | PbGetFloat(9))
  ("" | StringToBytes | PbFields | Count)
]"#,
  );
  assert_eq!(
    v.to_string(),
    r#"["0a0341646110ac021d07000000250000ac41100532020801" "Ada" 5 7 21.5 1 -1 true false 0 "" 0 0.0 0]"#
  );
  // What is not a message ends, with an error.
  for (bytes, expected) in [
    ("0a0541", "cut short"),
    ("0a", "cut short"),
    ("0a80", "cut short"),
    ("250000", "cut short"),
    ("0affffffffffffffff7f", "overflow"),
    ("0affffffffffffffffffff", "cut short"),
    ("0b", "wire type 3"),
  ] {
    let e = failure(&format!(
      r#"@include("protobuf.otr")  "{bytes}" | HexToBytes | PbFields"#
    ));
    assert!(e.contains(expected), "{bytes}: {e}");
  }
  let e = failure(r#"@include("protobuf.otr")  300 | PbVarint(2) | PbFields | PbGetString(2)"#);
  assert!(e.contains("field 2 has wire type 0, not 2"), "{e}");
}

// --- end to end ---

/// The worked examples of teslamotors/vehicle-command's protocol.md
/// (c5bdbc35), from the published test keys to the signed message, in
/// `signed-command.otr`. The document gives every value here but three: the
/// messages, which `protoc --encode` wrote from the document's text and .proto
/// files, and the tag of the HMAC command, which it describes without an
/// example (Python's `hmac` gave this one).
#[test]
fn a_command_is_signed_as_the_protocols_document_says() {
  let answer = "321212102c907bd76c640d360b3027dc7404efde3a0208036a2432220a20996c1fe38331be138f8039c194b14db2198846ed7d8251e6749284d7b32ea0027a5c0806124104c7a1f47138486aa4729971494878d33b1a24e39571f748a6e16c5955b3d877d3a6aaa0e955166474af5d32c410f439a2234137ad1bb085fd4e8813c958f11d971a104c463f9cc0d3d26906e982ed224adde6255a0a00009203101588d5a30eabc6f8fc9a951b11f6fd11";
  let out = outcome(include_str!("signed-command.otr"), &[("answer", answer)]).unwrap();
  let expected = [
    ("public", PUBLIC),
    (
      "request",
      "320208033a1212102c907bd76c640d360b3027dc7404efde72430a4104b2b6bc68c2da0665ce656815594996c62394edd8bea905fe781a754fe6a845a714330902f225e9269d466e05b349981fda9d85cc23c6fb444aa73b629105dc6e9a03101588d5a30eabc6f8fc9a951b11f6fd11",
    ),
    ("epoch", "4c463f9cc0d3d26906e982ed224adde6"),
    ("key", "1b2fce19967b79db696f909cff89ea9a"),
    (
      "session-info-key",
      "fceb679ee7bca756fcd441bf238bf2f338629b41d9eb9c67be1b32c9672ce300",
    ),
    (
      "session-info-tag",
      "996c1fe38331be138f8039c194b14db2198846ed7d8251e6749284d7b32ea002",
    ),
    ("action", "120452020801"),
    (
      "gcm-meta",
      "000105010103021135594a333031323334353637383941424303104c463f9cc0d3d26906e982ed224adde6040400000a5f050400000007070400000002ff",
    ),
    ("ciphertext", "38038e8c0f2e"),
    ("gcm-tag", "c228e0ff64991481db3a7bbc133696c5"),
    (
      "gcm-command",
      "320208033a1212102c907bd76c640d360b3027dc7404efde520638038e8c0f2e6a80010a430a4104b2b6bc68c2da0665ce656815594996c62394edd8bea905fe781a754fe6a845a714330902f225e9269d466e05b349981fda9d85cc23c6fb444aa73b629105dc6e2a390a104c463f9cc0d3d26906e982ed224adde6120cdbf79447fa156674dae1caed1807255f0a00002a10c228e0ff64991481db3a7bbc133696c59a031058406580528b6a5301391800b4fe9b99a00302",
    ),
    (
      "hmac-tag",
      "f3c24554a00e42160e6acef6dd4f1c8ef9c30ed6391ec818d75663bee00a47f0",
    ),
    (
      "hmac-command",
      "320208033a1212102c907bd76c640d360b3027dc7404efde52061204520208016a82010a430a4104b2b6bc68c2da0665ce656815594996c62394edd8bea905fe781a754fe6a845a714330902f225e9269d466e05b349981fda9d85cc23c6fb444aa73b629105dc6e423b0a104c463f9cc0d3d26906e982ed224adde610071d5f0a00002220f3c24554a00e42160e6acef6dd4f1c8ef9c30ed6391ec818d75663bee00a47f09a031058406580528b6a5301391800b4fe9b99a00302",
    ),
    ("response", "0a020800"),
  ];
  for (name, expected) in expected {
    assert_eq!(
      out.as_table().unwrap().get(name).and_then(Var::as_str),
      Some(expected),
      "{name}"
    );
  }
  for (name, expected) in [
    ("counter", Var::Int(6)),
    ("clock-time", Var::Int(2650)),
    ("authentic", Var::Bool(true)),
    ("forged", Var::Bool(false)),
  ] {
    assert_eq!(out.as_table().unwrap().get(name), Some(&expected), "{name}");
  }
}
