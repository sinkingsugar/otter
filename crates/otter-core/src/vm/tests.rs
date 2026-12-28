//! The VM on hand-written code: what a slot holds, who owns it, and what a
//! failure says. Whole programs are in `otter-lang/tests/flat.rs`.

use std::sync::Arc;

use super::*;
use crate::compose::Binding::{Local, Mesh};
use crate::flow::{CompiledFlow, NO_NODE};
use crate::inline::Kind;
use crate::shards::Operand;
use crate::types::Type;
use crate::var::Table;

fn flow(ops: impl IntoIterator<Item = Op>) -> CompiledFlow {
  let any = Type::any();
  // Of the kinds the test says, not those of `any`.
  let instruction = |op| Instruction {
    op,
    ..Instruction::new(None, "test", any, any)
  };
  let code: Vec<_> = ops.into_iter().map(instruction).collect();
  CompiledFlow {
    nodes: Vec::new(),
    output: any,
    analysis: Default::default(),
    leaf: false,
    pc_nodes: vec![NO_NODE; code.len()],
    lowered: None,
    origins: None,
    program: Default::default(),
    code,
  }
}

/// Runs a flow on these locals, which get the temporary for the run.
fn run_on(
  flow: &CompiledFlow,
  from: usize,
  input: Var,
  locals: &mut Vec<Var>,
  mesh: &mut [Var],
) -> Result<(usize, Var)> {
  locals.push(Var::None);
  let result = run(flow, from, input, locals, mesh, None, None);
  let temporary = locals.pop().expect("just pushed");
  assert!(temporary.is_plain(), "the temporary holds {temporary}");
  result
}

fn value(ops: impl IntoIterator<Item = Op>, input: Var, locals: &mut Vec<Var>) -> Result<Var> {
  run_on(&flow(ops), 0, input, locals, &mut []).map(|(_, value)| value)
}

fn int(n: i64) -> Operand {
  Operand::Const(Var::Int(n))
}

fn text(s: &str) -> Operand {
  Operand::Const(Var::string(s))
}

fn add(rhs: Operand, kind: Kind) -> Op {
  Op::Arith(BinOp::Add, rhs, kind)
}

fn take(key: Operand) -> Op {
  Op::Take(key, Kind::Any)
}

fn table(entries: Vec<(&str, Var)>) -> Var {
  Var::from_table(entries.into_iter().collect::<Table>())
}

#[test]
fn tags() {
  // SAFETY: `Var` is `repr(u8)`.
  let tag = |v: Var| unsafe { (&raw const v).cast::<u8>().read() };
  assert_eq!(tag(Var::Bool(true)), BOOL);
  assert_eq!(tag(Var::Int(0)), INT);
  assert_eq!(tag(Var::Float(0.0)), FLOAT);
  // Where a constant's number is read (`code::float_at`).
  let one = Var::Float(1.5);
  // SAFETY: inside the value, and aligned as one.
  let number = unsafe { (&raw const one).byte_add(8).cast::<f64>().read() };
  assert_eq!(number, 1.5);
}

/// What entries are read from is let go of when only the run held it.
#[test]
fn a_temporary_read_for_its_entries_ends() {
  let given = Arc::new(vec![Var::Int(1)]);
  let input = || {
    table(vec![(
      "a",
      table(vec![("b", Var::from_seq(given.clone()))]),
    )])
  };
  let result = value([take(text("a")), take(text("b"))], input(), &mut vec![]);
  assert_eq!(result.unwrap(), Var::from_seq(given.clone()));
  assert_eq!(Arc::strong_count(&given), 1);
}

/// Two ways to one place, the value of the one in a slot: it moves on the way.
#[test]
fn a_jump_takes_its_value_along() {
  for (flag, wanted) in [(true, Var::Int(5)), (false, Var::Bool(false))] {
    let ops = [
      Op::Get(Local(0)),
      Op::JumpIfNot(3),
      Op::Const(Var::Int(5)),
      Op::Set(Local(1), Kind::Any, true),
      Op::Const(Var::None),
      Op::Get(Local(1)),
    ];
    let mut locals = vec![Var::Bool(flag), Var::None];
    let got = value(ops, Var::string("before"), &mut locals).unwrap();
    assert_eq!(got, wanted);
  }
}

/// Kept as a value, not read by a jump.
#[test]
fn equality_of_any_two_values() {
  let values = [
    Var::Int(1),
    Var::Int(2),
    Var::Float(1.0),
    Var::Bool(true),
    Var::Bool(false),
    Var::None,
    Var::string("1"),
  ];
  for a in &values {
    for b in &values {
      for negate in [false, true] {
        let mut locals = vec![Var::None];
        let equal = Op::Equal(negate, Operand::Const(b.clone()));
        let set = Op::Set(Local(0), Kind::Plain, true);
        let ops = [equal, set, Op::Const(Var::None), Op::Get(Local(0))];
        let got = value(ops, a.clone(), &mut locals).unwrap();
        let wanted = Var::Bool(values::values_equal(a, b) != negate);
        assert_eq!(got, wanted, "{a} and {b}, {negate}");
      }
    }
  }
}

/// By a number, whatever the sign and the width of the other.
#[test]
fn remainders_have_the_sign_of_the_input() {
  let by = |n| Op::Arith(BinOp::Mod, int(n), Kind::Int);
  let wide = 1 << 32;
  for x in [
    0,
    1,
    6,
    7,
    -1,
    -7,
    -8,
    wide - 1,
    wide,
    wide + 5,
    i64::MAX,
    i64::MIN,
  ] {
    for n in [1, 7, 0x7fff_ffff, 0x8000_0000, -1, -7] {
      let result = value([by(n)], Var::Int(x), &mut vec![]).unwrap();
      assert_eq!(result, Var::Int(x.wrapping_rem(n)), "{x} by {n}");
    }
  }
  assert!(value([by(0)], Var::Int(1), &mut vec![]).is_err());
}

/// Reads whose result goes where what they read is: the read ends first.
#[test]
fn takes_read_the_temporary_before_writing_it() {
  let input = || table(vec![("a", table(vec![("b", Var::Int(5))]))]);
  let out = value([take(text("a")), take(text("b"))], input(), &mut vec![]);
  assert_eq!(out.unwrap(), Var::Int(5));
  let out = value(
    [Op::TakeSlot(0, Kind::Any), Op::TakeSlot(0, Kind::Any)],
    input(),
    &mut vec![],
  );
  assert_eq!(out.unwrap(), Var::Int(5));
  let out = value([take(int(0))], Var::float4(1.0, 2.0, 3.0, 4.0), &mut vec![]);
  assert_eq!(out.unwrap(), Var::Float(1.0));
  // An index out of range, a slot of a value that is no table.
  let seq = Var::seq(vec![Var::Int(1)]);
  assert!(value([take(int(-1))], seq, &mut vec![]).is_err());
  for not_a_table in [Var::Int(1), Var::None] {
    assert!(value([Op::TakeSlot(0, Kind::Any)], not_a_table, &mut vec![]).is_err());
  }
}

/// An entry read only to compare or to read further is lent: no reference
/// is counted, and none is dropped, whether the reader succeeds or fails.
#[test]
fn a_lent_entry_is_forgotten_by_its_reader() {
  let inner = Arc::new(vec![Var::string("x"), Var::string("y")]);
  let held = |inner: &Arc<Vec<Var>>| vec![table(vec![("s", Var::from_seq(inner.clone()))])];
  let entry = || [Op::get(Local(0)), take(text("s"))];
  let reads: [(Vec<Op>, bool); 4] = [
    (vec![take(int(1))], true),
    (vec![take(int(7))], false),
    (vec![take(text("no key of a sequence"))], false),
    (
      vec![Op::Assert(true, int(3)), Op::Const(Var::Int(0))],
      false,
    ),
  ];
  for (reads, succeeds) in reads {
    let mut locals = held(&inner);
    let out = value(entry().into_iter().chain(reads), Var::None, &mut locals);
    assert_eq!(out.is_ok(), succeeds, "{out:?}");
    drop(out);
    assert_eq!(Arc::strong_count(&inner), 2);
    drop(locals);
    assert_eq!(Arc::strong_count(&inner), 1);
  }
  // Compared, and gone on from both ways.
  for wanted in [Var::from_seq(inner.clone()), Var::Int(1)] {
    let mut locals = held(&inner);
    let ops = entry().into_iter().chain([
      Op::Equal(false, Operand::Const(wanted.clone())),
      Op::JumpIfNot(6),
      Op::Const(Var::Int(1)),
      Op::Jump(7),
      Op::Const(Var::Int(2)),
    ]);
    let out = value(ops, Var::None, &mut locals).unwrap();
    assert_eq!(out == Var::Int(1), wanted != Var::Int(1));
    drop((wanted, locals));
    assert_eq!(Arc::strong_count(&inner), 1);
  }
}

#[test]
fn numeric_chains_read_a_number_before_writing_over_it() {
  let out = value(
    [
      add(int(1), Kind::Int),
      Op::Arith(BinOp::Multiply, int(2), Kind::Int),
      add(int(2), Kind::Int),
    ],
    Var::Int(1),
    &mut vec![],
  );
  assert_eq!(out.unwrap(), Var::Int(6));
  let more = Op::Compare(Cmp::More, int(0), Kind::Int);
  let out = value([add(int(1), Kind::Int), more], Var::Int(1), &mut vec![]);
  assert_eq!(out.unwrap(), Var::Bool(true));
  let f3 = Operand::Const(Var::float3(1.0, 2.0, 3.0));
  let out = value(
    [
      add(f3.clone(), Kind::Plain),
      Op::Arith(BinOp::Multiply, f3, Kind::Plain),
    ],
    Var::float3(0.0, 0.0, 0.0),
    &mut vec![],
  );
  assert_eq!(out.unwrap(), Var::float3(1.0, 4.0, 9.0));
}

/// Whatever compose said of the types, an instruction does what
/// `math::arith` and `compare` do with the values it finds.
#[test]
fn a_wrong_kind_is_only_slower() {
  let numbers = [
    Var::Int(7),
    Var::Float(2.5),
    Var::string("no number"),
    Var::Int(-2),
    Var::Int(i64::MAX),
    Var::Int(0),
    Var::Float(f64::NAN),
    Var::float2(1.0, -2.0),
    Var::float4(1.0, 2.0, 3.0, 4.0),
  ];
  let numbers = &numbers[..if cfg!(miri) { 3 } else { 9 }];
  let kinds = [Kind::Int, Kind::Float, Kind::Any, Kind::Plain, Kind::Float4];
  let kinds = &kinds[..if cfg!(miri) { 2 } else { 5 }];
  let show = |r: Result<Var>| r.map(|v| v.to_string()).map_err(|e| e.to_string());
  for (a, b) in numbers
    .iter()
    .flat_map(|a| numbers.iter().map(move |b| (a, b)))
  {
    for &kind in kinds {
      for bound in [false, true] {
        let rhs = || {
          if bound {
            Operand::Bound(Local(0))
          } else {
            Operand::Const(b.clone())
          }
        };
        for op in BIN_OPS {
          let got = value(
            [Op::Arith(op, rhs(), kind)],
            a.clone(),
            &mut vec![b.clone()],
          );
          let wanted = math::arith(op, op.name(), a, b);
          assert_eq!(show(got), show(wanted), "{a} {} {b} as {kind:?}", op.name());
        }
        for cmp in CMPS {
          let ops = [
            Op::Compare(cmp, rhs(), kind),
            Op::JumpIf(4),
            Op::Const(Var::Bool(false)),
            Op::Jump(5),
            Op::Const(Var::Bool(true)),
          ];
          let got = value(ops, a.clone(), &mut vec![b.clone()]);
          let wanted = crate::shards::compare(a, b.clone()).map(|o| Var::Bool(cmp.holds(o)));
          assert_eq!(show(got), show(wanted), "{a} {cmp:?} {b} as {kind:?}");
        }
      }
    }
  }
}

#[cfg(any(debug_assertions, feature = "output-checks"))]
#[test]
fn a_key_read_checks_its_output() {
  let mut flow = flow([take(text("a"))]);
  flow.code[0].check = ("Take", Type::int());
  let input = table(vec![("a", Var::string("not an int"))]);
  assert!(run_on(&flow, 0, input, &mut vec![], &mut []).is_err());
}

#[test]
fn a_constructor_reuses_what_nothing_shares() {
  // The sequence a run is given, consumed by the first constructor.
  let mut buffer = Vec::with_capacity(8);
  buffer.push(Var::Int(1));
  let allocation = buffer.as_ptr();
  let make = |items: &[i64]| Op::SeqMake(items.iter().map(|n| int(*n)).collect());
  let out = value([make(&[3, 4])], Var::seq(buffer), &mut vec![]).unwrap();
  assert_eq!(out.as_seq().map(<[Var]>::as_ptr), Some(allocation));
  assert_eq!(out, Var::seq(vec![Var::Int(3), Var::Int(4)]));
  // A shared one is left as it is.
  let snapshot = out;
  let out = value([make(&[5])], snapshot.clone(), &mut vec![]).unwrap();
  assert_eq!(snapshot, Var::seq(vec![Var::Int(3), Var::Int(4)]));
  assert_eq!(out, Var::seq(vec![Var::Int(5)]));
}

/// A table made of entries of the one it replaces: in place when nothing
/// else holds it, and never seen through another name.
#[test]
fn a_table_keeps_the_entries_it_is_made_of() {
  let shape = Shape::new(["a", "b", "c"]);
  let whole = |a, b, c| Var::from_table(Table::with_shape(shape, [a, b, c]));
  let of = |slot, to| {
    [
      Op::get(Local(0)),
      Op::TakeSlot(slot, Kind::Any),
      Op::Set(Local(to), Kind::Any, true),
    ]
  };
  // `{a: input b: t.b c: t.a}`, then `{a: t.a b: "new" c: t.c}`.
  let ops = || {
    let mut ops = vec![Op::Set(Local(1), Kind::Any, true)];
    ops.extend(of(1, 2));
    ops.extend(of(0, 3));
    let operands = [1, 2, 3].map(|i| Operand::Bound(Local(i)));
    ops.extend([
      Op::TableMake(shape, operands.to_vec()),
      Op::Set(Local(0), Kind::Any, false),
    ]);
    ops.extend(of(0, 4));
    ops.extend(of(2, 5));
    ops.extend([
      Op::TableMake(
        shape,
        vec![
          Operand::Bound(Local(4)),
          text("new"),
          Operand::Bound(Local(5)),
        ],
      ),
      Op::Set(Local(0), Kind::Any, false),
    ]);
    ops
  };
  let start = || whole(Var::string("x"), Var::string("y"), Var::string("z"));
  for shared in [false, true] {
    let table = start();
    let other = shared.then(|| table.clone());
    let mut locals = vec![table];
    locals.resize(6, Var::None);
    let out = value(ops(), Var::string("in"), &mut locals).unwrap();
    let wanted = whole(Var::string("in"), Var::string("new"), Var::string("x"));
    assert_eq!((&out, &locals[0]), (&wanted, &wanted));
    if let Some(other) = other {
      assert_eq!(other, start(), "the other name kept its table");
    }
  }
}

#[test]
fn a_value_nothing_reads_is_let_go_before_a_push() {
  for through_take in [false, true] {
    for replacement in [Op::Const(Var::Int(1)), Op::get(Local(1))] {
      let items = Arc::new(vec![Var::Int(7)]);
      let allocation = Arc::as_ptr(&items);
      let mut locals = vec![Var::from_seq(items), Var::Int(1)];
      let captured = Var::seq(vec![locals[0].clone()]);
      let (input, mut ops) = if through_take {
        (Var::seq(vec![captured]), vec![take(int(0))])
      } else {
        (captured, vec![])
      };
      ops.extend([replacement, Op::Push(Local(0))]);
      assert_eq!(value(ops, input, &mut locals).unwrap(), Var::Int(1));
      let Var::Seq(items) = &locals[0] else {
        unreachable!()
      };
      assert_eq!(Arc::as_ptr(items), allocation, "grown in place");
      assert_eq!(items.as_slice(), &[Var::Int(7), Var::Int(1)]);
    }
  }
}

#[test]
fn a_slot_outside_the_frame_is_refused() {
  for (binding, locals, mesh) in [(Local(2), 2, 4), (Mesh(3), 4, 3)] {
    let result = std::panic::catch_unwind(|| {
      let (mut locals, mut mesh) = (vec![Var::Int(1); locals], vec![Var::Int(2); mesh]);
      run_on(
        &flow([Op::get(binding)]),
        0,
        Var::None,
        &mut locals,
        &mut mesh,
      )
    });
    assert!(result.is_err(), "{binding:?}");
  }
}

#[test]
fn the_engine_takes_over_at_a_fallback_and_comes_back() {
  let items = Arc::new(vec![Var::Int(7)]);
  let allocation = Arc::as_ptr(&items);
  let mut locals = vec![Var::from_seq(items)];
  let flow = flow([
    Op::Const(Var::None),
    Op::Fallback,
    Op::Const(Var::Int(1)),
    Op::Push(Local(0)),
  ]);
  let (next, _) = run_on(&flow, 0, Var::None, &mut locals, &mut []).unwrap();
  assert_eq!(next, 1);
  // It may come back with a value that shares the sequence: let go before
  // the push.
  let input = Var::seq(vec![locals[0].clone()]);
  let (end, output) = run_on(&flow, next + 1, input, &mut locals, &mut []).unwrap();
  assert_eq!((end, output), (4, Var::Int(1)));
  let Var::Seq(items) = &locals[0] else {
    unreachable!()
  };
  assert_eq!(Arc::as_ptr(items), allocation);
}

/// Back from the engine in the middle of a loop, the code goes on to before
/// where that run started. Miri checks that it may.
#[test]
fn a_run_that_starts_in_a_loop_goes_round_it() {
  let mut locals = vec![Var::Int(0), Var::Int(3)];
  let flow = flow([
    Op::LoopTest(Local(1), 4),
    Op::Fallback,
    Op::Inc(Local(0)),
    Op::Jump(0),
    Op::get(Local(0)),
  ]);
  let mut from = 0;
  for _ in 0..3 {
    let (at, _) = run_on(&flow, from, Var::None, &mut locals, &mut []).unwrap();
    assert_eq!(at, 1);
    from = at + 1;
  }
  let (end, output) = run_on(&flow, from, Var::None, &mut locals, &mut []).unwrap();
  assert_eq!((end, output), (5, Var::Int(3)));
}

#[test]
fn a_sequence_pushed_onto_itself_is_as_it_was() {
  let old = Var::seq(vec![Var::string("element")]);
  let mut locals = vec![old.clone()];
  let twice = [Op::get(Local(0)), Op::Push(Local(0)), Op::Push(Local(0))];
  assert_eq!(value(twice, Var::None, &mut locals).unwrap(), old);
  let wanted = Var::seq(vec![Var::string("element"), old.clone(), old.clone()]);
  assert_eq!(locals[0], wanted);
  // And a table put into itself.
  let shape = Shape::new(["a", "b"]);
  let of = |a, b| Var::from_table(Table::with_shape(shape, [a, b]));
  let old = of(Var::Int(1), Var::Int(2));
  let mut locals = vec![old.clone()];
  let ops = [Op::get(Local(0)), Op::SetSlot(Local(0), 1)];
  assert_eq!(value(ops, Var::None, &mut locals).unwrap(), old);
  assert_eq!(locals[0], of(Var::Int(1), old));
}

/// Loads, writes, counts and sums at random, against doing them one by one
/// on owned values.
#[test]
fn places_match_owned_execution() {
  let initial = vec![Var::string("held"), Var::Int(3), Var::Int(4)];
  let (mut locals, mut mesh) = (initial.clone(), initial.clone());
  let (mut expected_locals, mut expected_mesh) = (initial.clone(), initial);
  let mut expected = Var::None;
  let mut seed = 42u64;
  for _ in 0..if cfg!(miri) { 40 } else { 400 } {
    let input = expected.clone();
    let mut code = Vec::new();
    for _ in 0..20 {
      seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
      let index = (seed >> 32) as usize % 3;
      let (binding, frame) = if seed >> 9 & 1 == 0 {
        (Local(index), &mut expected_locals)
      } else {
        (Mesh(index), &mut expected_mesh)
      };
      code.push(match ((seed >> 40) % 5, &mut frame[index], &expected) {
        (0, ..) => {
          expected = Var::Int(7);
          Op::Const(Var::Int(7))
        }
        (1, slot, _) => {
          expected = slot.clone();
          Op::get(binding)
        }
        (2, slot, _) => {
          *slot = expected.clone();
          Op::set(binding)
        }
        (3, Var::Int(n), _) => {
          *n += 1;
          expected = Var::Int(*n);
          Op::Inc(binding)
        }
        (_, _, Var::Int(n)) => {
          expected = Var::Int(n + 2);
          add(int(2), Kind::Int)
        }
        _ => {
          expected = Var::string("replacement");
          Op::Const(expected.clone())
        }
      });
    }
    let flow = flow(code);
    let (index, actual) = run_on(&flow, 0, input, &mut locals, &mut mesh).unwrap();
    assert_eq!((index, &actual), (20, &expected));
    assert_eq!((&locals, &mesh), (&expected_locals, &expected_mesh));
  }
}

#[test]
fn clear_unsets_a_slot_and_moves_a_value_still_read() {
  let items = Arc::new(vec![Var::Int(7)]);
  let mut locals = vec![Var::from_seq(items.clone()), Var::from_seq(items.clone())];
  let ops = [Op::get(Local(0)), Op::Clear(Local(0)), Op::Clear(Local(1))];
  let out = value(ops, Var::None, &mut locals).unwrap();
  assert_eq!(locals, [Var::None, Var::None]);
  assert!(matches!(&out, Var::Seq(read) if Arc::ptr_eq(read, &items)));
  drop(out);
  assert_eq!(Arc::strong_count(&items), 1);
}

#[test]
fn jumps_branch_and_loop() {
  // A `Repeat` of three over `Inc(local 0)`, the input kept in local 1 and
  // the counter in local 2.
  let mut locals = vec![Var::Int(0), Var::None, Var::None];
  let ops = [
    Op::Const(Var::Int(9)),
    Op::set(Local(1)),
    Op::Const(Var::Int(3)),
    Op::set(Local(2)),
    Op::LoopTest(Local(2), 8),
    Op::get(Local(1)),
    Op::Inc(Local(0)),
    Op::Jump(4),
    Op::get(Local(1)),
  ];
  assert_eq!(value(ops, Var::None, &mut locals).unwrap(), Var::Int(9));
  assert_eq!(locals[0], Var::Int(3));
  // A conditional jump takes a Bool; anything else is an error.
  for (op, jumps_on) in [(Op::JumpIfNot(3), false), (Op::JumpIf(3), true)] {
    for flag in [true, false] {
      let ops = [
        Op::Const(Var::Bool(flag)),
        op.clone(),
        Op::Const(Var::Int(1)),
      ];
      let wanted = if flag == jumps_on {
        Var::Bool(flag)
      } else {
        Var::Int(1)
      };
      assert_eq!(value(ops, Var::None, &mut vec![]).unwrap(), wanted);
    }
    let ops = [Op::Const(Var::Int(1)), op, Op::Const(Var::Int(2))];
    let err = value(ops, Var::None, &mut vec![]).unwrap_err();
    assert!(err.to_string().contains("Bool"), "{err}");
  }
  let err = value([Op::LoopTest(Local(0), 1)], Var::None, &mut vec![Var::None]).unwrap_err();
  assert!(err.to_string().contains("times"), "{err}");
}

/// A straight line longer than what is held back of the fuel at once
/// (`code::STRAIGHT`), stopped around every place it is looked at.
#[test]
fn a_long_straight_line_stops_at_the_exact_unit() {
  let length = if cfg!(miri) { 4200 } else { 9000 };
  let ops = std::iter::repeat_n(add(int(1), Kind::Int), length);
  let flow = flow(ops);
  let near = |at: usize| at.saturating_sub(2)..at + 3;
  let cuts = [1, 2048, 4096, 4097, 8192, length]
    .map(near)
    .into_iter()
    .flatten();
  for fuel in cuts.filter(|f| *f > 0) {
    let budget = crate::Budget {
      fuel: Some(fuel as u64),
      ..Default::default()
    };
    let meter = Meter::runtime(&budget);
    let mut locals = [Var::None];
    let result = run(
      &flow,
      0,
      Var::Int(0),
      &mut locals,
      &mut [],
      Some(&meter),
      None,
    );
    assert_eq!(result.is_ok(), fuel >= length, "{fuel}");
    let spent = fuel.min(length) as u64 + u64::from(fuel < length);
    assert_eq!(meter.fuel_used(), spent);
    if let Ok((_, value)) = result {
      assert_eq!(value, Var::Int(length as i64));
    }
  }
}
/// `Instruction` adds the output check in checking builds.
#[test]
fn an_instruction_of_a_flow_is_48_bytes() {
  assert_eq!(size_of::<Op>(), 48);
}

#[test]
fn texts_are_equal_when_their_bytes_are() {
  for len in 0..40 {
    let text: String = ('a'..='z').cycle().take(len).collect();
    let x = Var::string(&text);
    // SAFETY: values of the test.
    unsafe {
      assert!(equal(&x, &Var::string(&text)) && equal(&x, &x));
      assert!(!equal(&x, &Var::string(&format!("{text}."))) && !equal(&x, &Var::None));
      for i in 0..len {
        let mut other = text.clone().into_bytes();
        other[i] = b'.';
        let other = Var::string(std::str::from_utf8(&other).expect("ASCII"));
        assert!(!equal(&x, &other), "{len}, {i}");
      }
    }
  }
}

/// A text put at the end of itself and of others; the ones it was made of
/// stay as they were.
#[test]
fn a_text_grows_without_changing_what_shares_it() {
  let shared = Var::string("ab");
  let mut locals = vec![shared.clone(), Var::string("é")];
  let ops = [
    Op::get(Local(0)),
    Op::Append(Local(0)),
    Op::Append(Local(1)),
  ];
  let out = value(ops, Var::None, &mut locals).unwrap();
  assert_eq!(out, shared, "passed through as it was");
  assert_eq!(locals, [Var::string("abab"), Var::string("éab")]);
  let failed = value(
    [Op::Append(Local(0))],
    Var::Int(1),
    &mut vec![Var::string("")],
  );
  assert!(failed.unwrap_err().to_string().contains("not a string"));
}

/// The register code of a flow, for `locals` slots and its temporary.
fn code(ops: Vec<Op>, locals: usize) -> Vec<Ins> {
  flow(ops).program(locals + 1).program.code.clone()
}

/// A loop's jump back trusts its counter to be an Int only when the loop is
/// entered by its test alone. The first has a jump into it from after its
/// end, with the counter none by then
/// (.agent-handoffs/reviews/2026-12-28-9220729-astra-vpv5.md, F1); in the
/// second the engine goes on in the middle; in the third the counter is set.
#[test]
fn a_loop_entered_past_its_test_looks_at_its_counter() {
  let entered_from_after = || {
    vec![
      Op::Const(Var::Int(0)),
      Op::Set(Local(0), Kind::Any, false),
      Op::LoopTest(Local(0), 5),
      Op::Inc(Local(1)),
      Op::Jump(2),
      Op::Const(Var::None),
      Op::Set(Local(0), Kind::Any, false),
      Op::Jump(3),
    ]
  };
  let resumed = vec![
    Op::LoopTest(Local(0), 4),
    Op::Fallback,
    Op::Inc(Local(1)),
    Op::Jump(0),
  ];
  let set = vec![
    Op::Pass,
    Op::LoopTest(Local(0), 5),
    Op::Const(Var::Int(0)),
    Op::Set(Local(0), Kind::Int, false),
    Op::Jump(1),
  ];
  let whole = vec![
    Op::LoopTest(Local(0), 3),
    Op::Inc(Local(1)),
    Op::Jump(0),
    Op::get(Local(1)),
  ];
  let count = |ops: Vec<Op>, wanted| code(ops, 2).iter().filter(|i| i.code == wanted).count();
  for ops in [entered_from_after(), resumed, set] {
    assert_eq!(count(ops.clone(), Code::LoopBackInt), 0);
    assert_eq!(count(ops, Code::LoopBack), 1);
  }
  assert_eq!(count(whole, Code::LoopBackInt), 1);
  // Its checked jump back finds that there is no Int.
  let mut locals = vec![Var::None, Var::Int(0)];
  let failed = value(entered_from_after(), Var::None, &mut locals).unwrap_err();
  assert!(
    failed.to_string().contains("times is not an Int"),
    "{failed}"
  );
  assert_eq!(locals[1], Var::Int(1));
}

/// Were the translator to trust it all the same, the verifier would say so.
#[test]
#[cfg(any(debug_assertions, feature = "output-checks"))]
fn the_verifier_follows_every_way_to_a_trusted_counter() {
  use super::verify::{Bounds, verify};
  // Two loops, each with a way in that its test does not see.
  let jumped = vec![
    Op::LoopTest(Local(0), 3),
    Op::Inc(Local(1)),
    Op::Jump(0),
    Op::Const(Var::None),
    Op::Set(Local(0), Kind::Any, false),
    Op::Jump(1),
  ];
  let started = vec![
    Op::LoopTest(Local(0), 3),
    Op::Inc(Local(1)),
    Op::Jump(0),
    Op::get(Local(1)),
  ];
  for (ops, start, fails) in [
    (jumped, None, true),
    (started.clone(), Some(1), true),
    (started, None, false),
  ] {
    let flow = flow(ops);
    let program = &flow.program(3).program;
    let mut trusting = Program::default();
    trusting.code = program.code.clone();
    trusting.at = program.at.clone();
    trusting.consts = program.consts.clone();
    let back = |i: &&mut Ins| matches!(i.code, Code::LoopBack | Code::LoopBackInt);
    trusting.code.iter_mut().find(back).expect("a loop").code = Code::LoopBackInt;
    let starts: Vec<usize> = [0].into_iter().chain(start).collect();
    let bounds = Bounds {
      frame: 3,
      mesh: 0,
      starts: &starts,
      ir: &flow.code,
    };
    let verified = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
      verify(&trusting, 0, &bounds);
    }));
    assert_eq!(verified.is_err(), fails, "started at {starts:?}");
  }
}

/// `{n: r.n s: made} | Update(r)` takes the value out of the slot it is in, by
/// that slot's name or by another, when nothing reads it again: `SetSlot`
/// says so.
#[test]
fn a_record_takes_the_value_of_a_slot_nothing_reads_again() {
  let record = || table(vec![("n", Var::Int(1)), ("s", Var::string("old"))]).into_struct_tables();
  let shape = record().as_table().and_then(Table::shape).expect("fixed");
  let ops = |named: bool, read_again: bool| {
    let text = if named { 3 } else { 1 };
    let mut ops = vec![
      Op::Const(Var::Int(7)),
      Op::SeqMake(vec![int(1), int(2)]),
      Op::Set(Local(1), Kind::Any, true),
    ];
    if named {
      ops.extend([Op::get(Local(1)), Op::Set(Local(3), Kind::Any, true)]);
    }
    ops.extend([
      Op::get(Local(0)),
      Op::TakeSlot(0, Kind::Int),
      Op::Set(Local(2), Kind::Int, true),
      Op::TableMake(
        shape,
        vec![Operand::Bound(Local(2)), Operand::Bound(Local(text))],
      ),
      Op::Set(Local(0), Kind::Any, false),
      if read_again {
        Op::get(Local(text))
      } else {
        Op::Const(Var::None)
      },
    ]);
    ops
  };
  for (named, read_again) in [(false, false), (true, false), (false, true), (true, true)] {
    let code = code(ops(named, read_again), 4);
    let sets: Vec<_> = code.iter().filter(|i| i.code == Code::SetSlot).collect();
    let [set] = sets[..] else {
      panic!("one entry is set: {code:?}")
    };
    let why = format!("another name: {named}, read again: {read_again}");
    assert_eq!(set.x, u8::from(!read_again), "{why}");
    let mut locals = vec![record(), Var::None, Var::None, Var::None];
    let out = value(ops(named, read_again), Var::None, &mut locals).unwrap();
    let made = Var::seq(vec![Var::Int(1), Var::Int(2)]);
    assert_eq!(
      out,
      if read_again { made.clone() } else { Var::None },
      "{why}"
    );
    assert_eq!(
      locals[0],
      table(vec![("n", Var::Int(1)), ("s", made)]),
      "{why}"
    );
  }
}

/// What a run was given is copied into the record: it is not a slot's own.
#[test]
fn a_record_copies_what_its_run_was_given() {
  let fields =
    || vec![table(vec![("n", Var::Int(1)), ("s", Var::string("old"))]).into_struct_tables()];
  let Var::Table(record) = &fields()[0] else {
    unreachable!()
  };
  let shape = record.shape().expect("fixed");
  let made = |read_again: bool| {
    let mut ops = vec![
      Op::Set(Local(1), Kind::Any, true),
      Op::Const(Var::None),
      Op::TableMake(
        shape,
        vec![Operand::Bound(Local(2)), Operand::Bound(Local(1))],
      ),
      Op::Set(Local(0), Kind::Any, false),
    ];
    // The entry kept: `{n: r.n s: new} | Update(r)`.
    let keep = [
      Op::get(Local(0)),
      Op::TakeSlot(0, Kind::Int),
      Op::Set(Local(2), Kind::Int, true),
    ];
    ops.splice(1..1, keep);
    ops.push(match read_again {
      true => Op::get(Local(1)),
      false => Op::Const(Var::None),
    });
    ops
  };
  for read_again in [false, true] {
    let mut locals = fields();
    locals.extend([Var::None, Var::None]);
    let new: Arc<str> = Arc::from("new");
    let out = value(made(read_again), Var::from_string(new.clone()), &mut locals).unwrap();
    let wanted = if read_again {
      Var::string("new")
    } else {
      Var::None
    };
    assert_eq!(out, wanted);
    let record = table(vec![("n", Var::Int(1)), ("s", Var::string("new"))]);
    assert_eq!(locals[0], record);
    drop((out, locals));
    assert_eq!(Arc::strong_count(&new), 1);
  }
}

/// Arithmetic that hands its Int on in a register gives what the same does
/// slot by slot: at every overflow, and when a value is not the Int compose
/// said.
#[test]
fn chained_arithmetic_is_the_same_as_step_by_step() {
  let numbers = [0, 1, -1, 7, i64::MAX, i64::MIN, 1 << 40, -(1 << 40)];
  let ops = [BinOp::Add, BinOp::Subtract, BinOp::Multiply, BinOp::Mod];
  for x in numbers
    .map(Var::Int)
    .into_iter()
    .chain([Var::Float(1.5), Var::None])
  {
    for (first, second) in ops.iter().flat_map(|a| ops.iter().map(move |b| (*a, *b))) {
      for y in [3, -3, 1 << 33] {
        let other = Operand::Bound(Local(0));
        let chain = [
          Op::Arith(first, int(y), Kind::Int),
          Op::Arith(second, other.clone(), Kind::Int),
          Op::Arith(first, int(5), Kind::Int),
          Op::Compare(Cmp::Less, int(9), Kind::Int),
          Op::JumpIfNot(6),
          Op::Const(Var::Int(1)),
        ];
        let mut locals = vec![Var::Int(12)];
        let joined = value(chain.clone(), x.clone(), &mut locals).map_err(|e| e.to_string());
        crate::vm::code::literal(true);
        let single = value(chain, x.clone(), &mut locals).map_err(|e| e.to_string());
        crate::vm::code::literal(false);
        assert_eq!(joined, single, "{x} {} {y} {}", first.name(), second.name());
      }
    }
  }
}
