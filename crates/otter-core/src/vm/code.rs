//! Register code: what the VM runs. Translated from a flow's instructions
//! (`crate::inline`) when the flow first runs.
//!
//! The accumulator disappears here. At every instruction the translator
//! knows where the value it would hold is (`Loc`): in a slot of the frame, a
//! mesh slot, a constant, or the frame's last slot, which every frame has
//! for this (`TEMP` below: the temporary). So a load costs nothing, an
//! operation reads its operands where they are, and writes its result where
//! the next instruction would have put it.
//!
//! Compose's types choose the instruction (`Kind`), and every instruction
//! checks the values it finds: a wrong type is the slow path of the same
//! instruction. Only one thing is taken from the types unchecked: that a
//! slot of a plain type holds nothing to release. If that were wrong, the
//! value would leak; it would never be read as something else. And one thing
//! from the code itself: that a loop's counter is an Int where the loop jumps
//! back (`Translator::counts`).
//!
//! **Fuel** is one unit an instruction of the flow (`inline::Instruction`),
//! whatever the code here makes of it. `At` keeps, for each register
//! instruction, how many it stands for; `docs/runtime-recovery.md` §7.3
//! says how they are charged.

use crate::compose::Binding;
use crate::flow::CompiledFlow;
use crate::function::{CallCompiled, CompiledFunction};
use crate::inline::{Cmp, Convert, Instruction, Kind, Op};
use crate::shards::Operand;
use crate::shards::math::BinOp;
use crate::stackless::Control;
use crate::var::Var;
use crate::vm::{BOOL, FLOAT, INT};

/// A value's place: a byte offset from its frame, and which frame in the
/// low bits a value's alignment leaves free.
pub(crate) type Ref = u32;
pub(crate) const FRAME: Ref = 0;
pub(crate) const MESH: Ref = 1;
pub(crate) const CONST: Ref = 2;
pub(crate) const KIND_MASK: Ref = 31;
/// No value: a constructor with nothing to reuse, a call without an input.
pub(crate) const NOTHING: Ref = 3;

const SLOT: usize = size_of::<Var>();
const _: () = assert!(SLOT == 32 && align_of::<Var>() == 16);

fn place(kind: Ref, index: usize) -> Ref {
  u32::try_from(index)
    .ok()
    .and_then(|i| i.checked_mul(SLOT as u32))
    .expect("a frame's offsets fit u32")
    | kind
}

/// What an instruction does. `a`, `b` and `c` are its fields: places unless
/// said otherwise; a place without "any" is in the frame. A plain
/// destination holds nothing to release.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Code {
  // The first fifteen: `FIRST`.
  /// `a` (plain) becomes a copy of `b`.
  CopySlot,
  // Int and Float arithmetic into `a` (plain): `b` with `c`; `I`, with the
  // number `c` itself; `K`, with the Float at the byte `c` of the constants.
  AddInt,
  AddIntI,
  // `AddIntI` and `Inc`, then the `LoopBackInt` that comes next.
  AddIntILoop,
  IncLoop,
  /// `a` becomes the entry of the table `b` (any) at the number `c`.
  TakeSlot,
  /// A copy of `b` (any) becomes the entry at the number `c` of the table `a`
  /// (any).
  SetSlot,
  /// Calls the code at `b` (relative, in bytes), its arguments in the slots
  /// from `a` on; `c` is where its output goes. `x`: `RELEASES`, `OWNS`. A
  /// `Site` follows it.
  Call,
  /// Ends a call with `b` as its output. `x`: `RELEASES`, then the slots to
  /// release are listed in `Program::lists` from `a` on, after how many.
  Return,
  /// `AddIntI`, then the `Call` that comes next.
  AddIntICall,
  LessIntI,
  LessEqualIntI,
  MoreIntI,
  MoreEqualIntI,
  NotEqualIntI,
  // Jumps to `c` when the comparison holds of `a` and `b`; `I`, with the
  // number `b` itself; `K`, with the Float at the byte `b` of the constants.
  LessInt,
  LessEqualInt,
  MoreInt,
  MoreEqualInt,
  EqualIntI,
  /// `LoopBack` of a counter known to be an Int: `Translator::counts`.
  LoopBackInt,
  /// `a` not at zero counts down and jumps to `c`.
  LoopBack,
  LessFloat,
  LessEqualFloat,
  MoreFloat,
  MoreEqualFloat,
  LessFloatK,
  LessEqualFloatK,
  MoreFloatK,
  MoreEqualFloatK,
  /// The comparison `x` of `a` and `b` (any).
  JumpCompare,
  /// Jumps to `c` when whether `a` equals `b` (any) is `x`, its first bit;
  /// `BORROWED` as for `Assert`.
  JumpEqual,
  /// Jumps to `c` when `a` (any) is true, or false.
  JumpTrue,
  JumpFalse,
  Jump,
  /// `a` at zero jumps to `c`; otherwise it counts down.
  LoopTest,
  // Twelve that read the Int the instruction before them made from the
  // loop's register (`chain`); it is in its slot too: `a` of these,
  LessIntIC,
  LessEqualIntIC,
  MoreIntIC,
  MoreEqualIntIC,
  EqualIntIC,
  NotEqualIntIC,
  // and `b` of these.
  AddIntC,
  AddIntIC,
  SubIntC,
  MulIntC,
  MulIntIC,
  ModIntIC,
  /// `a` (any) counts one up.
  Inc,
  /// `a` (plain) becomes a copy of `b` (any).
  Copy,
  /// `a` (any) becomes a copy of `b` (any), and what it held is released.
  Assign,
  /// `a` (any) takes the value of `b`, which is left plain.
  Move,
  /// `a` is released.
  Drop,
  /// `a` (plain) holds the bits of `b` (any), without counting a reference.
  Lend,
  /// Only fuel.
  Nop,
  SubInt,
  MulInt,
  MulIntI,
  /// The remainder by `c`, a number above zero.
  ModIntI,
  AddFloat,
  /// `x`: the constant was an Int.
  AddFloatK,
  SubFloat,
  MulFloat,
  MulFloatK,
  DivFloat,
  /// Float4 vectors; `c` any.
  AddFloat4,
  /// Any arithmetic, `x` the operation; `b` and `c` any.
  Arith,
  /// The same, for the operations after `Divide`.
  ArithRest,
  /// `a` (plain) says whether the comparison `x` holds of `b` and `c` (any).
  Compare,
  /// `a` says whether `b` equals `c` (any), or not, when `x`.
  Equal,
  /// `a` becomes the element of `b` at `c`, or under the key `c` (any).
  Take,
  /// The same two, when one of the values is only lent. `x`: with
  /// `BORROWED`, `b` is the temporary and holds a loan, which ends; with
  /// `LENDS`, `a` is the temporary and gets one, for the next instruction.
  TakeLent,
  TakeSlotLent,
  /// A copy of `b` (any) goes at the end of the sequence `a` (any). With
  /// `x`, here and in the next two, `b` may be taken: nothing reads it again,
  /// and it is released if it is still there.
  Push,
  /// The text `b` (any) goes at the end of the text `a` (any).
  Append,
  /// A copy of `b` (any) becomes the entry of the table `a` (any) under the
  /// key `c` (any).
  SetKey,
  /// Fails unless whether `a` equals `b` (any) is `x`, its first bit; with
  /// `BORROWED`, `a` is a loan in the temporary, which ends.
  Assert,
  // `BORROWED` in these two and in `Count`: as for `TakeLent`.
  /// `a` becomes the number `b` as an Int, or as a Float.
  ToInt,
  ToFloat,
  /// `a` becomes the text of `b` (any).
  ToText,
  /// `a` becomes how many elements or characters `b` (any) has.
  Count,
  /// `a` becomes `b` if it is a number or a Bool with the tag `x`; else what
  /// the shard makes of it. `ENDS`: `b` is the temporary, which
  /// nothing reads again.
  Expect,
  /// `a` becomes the element at `c` (any) of the collection `b` (any), a
  /// table's in key order; with `x`, what a loop's index name is there: the
  /// key, or the index itself.
  Element,
  /// `a` becomes what the leaf shard makes of `b` (any).
  Leaf,
  /// `a` becomes what the flow's own instruction makes of `b` (any).
  Generic,
  /// `a` becomes the constructor's value: of the places in
  /// `Program::lists` from `c` on. `b` (or nothing) is a value to reuse for
  /// it; with `x`, what `a` holds may be reused. The
  /// place `NOTHING` is the entry `a`'s table has there.
  Make,
  /// `a` becomes the text of the operands of a sequence, listed as for
  /// `Make`; with `x`, all of them must be texts.
  Text,
  /// A call from a frame of the engine: `a` is its input or nothing; `c`,
  /// `x` and what follows as above.
  CallOut,
  /// Never run. After a call, which returns past it: the call site `a`.
  Site,
  /// Never run. Before a body's code: it addresses `a` bytes of slots, is
  /// the body `b` of its image, and its first straight line holds back `c`.
  Body,
  /// The same, `b` any.
  ReturnAny,
  /// Ends the flow, whose length is `c`, with `b` (any) as its output,
  /// taken from its slot when `x`.
  End,
  /// The engine goes on at the flow's instruction `c`, with `b` (any), taken
  /// when `x`.
  Stop,
}

/// `x` of a call or a return: slots of the callee hold something to release
/// when it ends (the caller says so of its arguments, the callee of the
/// rest).
pub(crate) const RELEASES: u8 = 1;
/// `x` of a call: its output goes where something may be to release.
pub(crate) const OWNS: u8 = 2;
/// `x` of a call alone: its caller has nothing to release and only returns
/// what it outputs, so a return from it may go on to that caller's own.
pub(crate) const TAIL: u8 = 16;

/// `x` of what reads the temporary: it holds the bits of a value something
/// else owns, without a reference counted. It is forgotten, not released,
/// before the instruction is done, or if it fails.
pub(crate) const BORROWED: u8 = 4;
/// `x` of what leaves such a loan for the next instruction.
pub(crate) const LENDS: u8 = 8;
/// `x` of `Expect`.
pub(crate) const ENDS: u8 = 128;

/// Where an instruction is told apart when the loop's one jump is not copied
/// to the end of each (`DIRECT`): the fifteen commonest, the first of
/// `Code`, are themselves, and every other is `OTHER`. LLVM copies a jump of
/// at most 16 targets without being told to; only it must see that there are
/// no more, or it adds a check that keeps it from it.
pub(crate) static FIRST: [Code; 256] = {
  let mut first = [OTHER; 256];
  let own = [
    Code::CopySlot,
    Code::AddInt,
    Code::AddIntI,
    Code::AddIntILoop,
    Code::IncLoop,
    Code::TakeSlot,
    Code::SetSlot,
    Code::Call,
    Code::Return,
    Code::AddIntICall,
    Code::LessIntI,
    Code::LessEqualIntI,
    Code::MoreIntI,
    Code::MoreEqualIntI,
    Code::NotEqualIntI,
  ];
  let mut i = 0;
  while i < own.len() {
    assert!(own[i] as usize == i);
    first[i] = own[i];
    i += 1;
  }
  assert!(OTHER as usize == i && i == 15);
  // What the loop is told of every entry.
  let mut i = 0;
  while i < first.len() {
    assert!(first[i] as u8 <= OTHER as u8);
    i += 1;
  }
  first
};
pub(crate) const OTHER: Code = Code::LessInt;

/// `x` of what makes an Int: what comes next, for the loop to tell apart
/// there without a look at it. The instructions that read the Int from the
/// loop's register, and what else often follows; sixteen, as for `FIRST`.
pub(crate) mod then {
  use super::Code;
  /// None of the others.
  pub(crate) const OTHER: u8 = 0;
  /// Set with the others: a branch on it is cheaper than a second jump.
  pub(crate) const KNOWN: u8 = 128;
  pub(crate) const ADD_INT_C: u8 = 1;
  pub(crate) const ADD_INT_I_C: u8 = 2;
  pub(crate) const SUB_INT_C: u8 = 3;
  pub(crate) const MUL_INT_C: u8 = 4;
  pub(crate) const MUL_INT_I_C: u8 = 5;
  pub(crate) const MOD_INT_I_C: u8 = 6;
  pub(crate) const LESS_INT_I_C: u8 = 7;
  pub(crate) const LESS_EQUAL_INT_I_C: u8 = 8;
  pub(crate) const MORE_INT_I_C: u8 = 9;
  pub(crate) const MORE_EQUAL_INT_I_C: u8 = 10;
  pub(crate) const EQUAL_INT_I_C: u8 = 11;
  pub(crate) const NOT_EQUAL_INT_I_C: u8 = 12;
  pub(crate) const LOOP_BACK_INT: u8 = 13;
  pub(crate) const RETURN: u8 = 14;
  pub(crate) const INC_LOOP: u8 = 15;

  pub(crate) fn of(code: Code) -> u8 {
    let which = match code {
      Code::AddIntC => ADD_INT_C,
      Code::AddIntIC => ADD_INT_I_C,
      Code::SubIntC => SUB_INT_C,
      Code::MulIntC => MUL_INT_C,
      Code::MulIntIC => MUL_INT_I_C,
      Code::ModIntIC => MOD_INT_I_C,
      Code::LessIntIC => LESS_INT_I_C,
      Code::LessEqualIntIC => LESS_EQUAL_INT_I_C,
      Code::MoreIntIC => MORE_INT_I_C,
      Code::MoreEqualIntIC => MORE_EQUAL_INT_I_C,
      Code::EqualIntIC => EQUAL_INT_I_C,
      Code::NotEqualIntIC => NOT_EQUAL_INT_I_C,
      Code::LoopBackInt => LOOP_BACK_INT,
      Code::Return => RETURN,
      Code::IncLoop => INC_LOOP,
      _ => return OTHER,
    };
    which | KNOWN
  }
}

#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub(crate) struct Ins {
  pub code: Code,
  pub x: u8,
  /// What a jump or a call pays, or gets back, when it leaves the straight
  /// line it is on (`Program::price`).
  pub fuel: i16,
  pub a: u32,
  pub b: u32,
  /// A jump's target, relative and in bytes.
  pub c: u32,
}

const _: () = assert!(size_of::<Ins>() == 16);

/// What a register instruction stands for.
#[derive(Clone, Copy, Debug)]
pub(crate) struct At {
  /// The flow's instruction it does, the one that fails if it fails.
  pub pc: u32,
  /// Whose code it is (`Program::home`).
  pub body: u32,
  /// Units spent once that one ran, and from here to the end of the
  /// straight line, this one included.
  pub lead: u16,
  pub tail: u16,
}

/// Units of a register instruction, until its line is priced: once what can
/// fail ran, once all did and the next here follows, and when it jumps.
#[derive(Clone, Copy, Default)]
struct Cost {
  lead: u16,
  through: u16,
  taken: u16,
}

/// The flow a part of a program is the code of.
#[derive(Clone, Copy)]
pub(crate) struct Home {
  /// Its instructions: never changed, and dropped with the flow, which
  /// outlives this.
  pub ir: *const Instruction,
  /// How many slots its frame has, the temporary the last.
  pub frame: u32,
}

/// A call site: what becomes of the callee's argument slots at its end.
/// Bits by slot; past the last bit, slots are owned.
pub(crate) struct Site {
  /// The flow's instruction.
  pub pc: u32,
  /// Slots holding a value the caller keeps for the callee.
  pub lent: u64,
  pub owned: u64,
  /// How many slots the arguments and the input take.
  pub slots: u32,
}

/// In a constructor's list: it makes a sequence.
pub(crate) const SEQUENCE: u32 = u32::MAX;

/// The slots a mask covers.
pub(crate) const MASKED: usize = 64;

/// Register code, and what its instructions name by index.
#[derive(Default)]
pub(crate) struct Program {
  pub code: Vec<Ins>,
  pub at: Vec<At>,
  pub consts: Vec<Var>,
  pub sites: Vec<Site>,
  /// The operands of constructors: of each, how many they are, what they
  /// make (`SEQUENCE`, or a table's shape), and their places. And the slots
  /// a body releases.
  pub lists: Vec<u32>,
  /// By `At::body`: the first by itself, since most programs have no other.
  first: Option<Home>,
  others: Vec<Home>,
}

// SAFETY: all else in it is `Send` and `Sync`. `Home::ir` addresses the
// instructions of a flow, which are too, never change, and outlive this: the
// flow owns its program, an image holds the bodies it has code of.
unsafe impl Send for Program {}
// SAFETY: as above.
unsafe impl Sync for Program {}

/// A flow's code on a frame of the engine. The flow owns it.
pub(crate) struct Framed {
  pub program: Program,
  /// Where the engine can enter, by the flow's instruction.
  entries: Vec<u32>,
  /// The slots of the frame, the temporary (the last) included.
  pub frame: usize,
  /// How many mesh slots it addresses.
  pub mesh: usize,
}

/// A function's body added to an image.
pub(crate) struct Added {
  /// Its first instruction there.
  pub entry: usize,
  pub reach: usize,
  pub mesh: usize,
  /// Its calls, still to be pointed at their targets: the instruction, and
  /// the flow's.
  pub calls: Vec<(usize, usize)>,
}

impl Framed {
  /// The code of a flow on frames with `frame` slots.
  pub(crate) fn new(flow: &CompiledFlow, frame: usize) -> Framed {
    let mut program = Program::default();
    let mut t = Translator::new(flow, frame, None, &mut program);
    t.translate();
    let (entries, mesh) = (t.entries(), t.mesh);
    drop(t);
    #[cfg(any(debug_assertions, feature = "output-checks"))]
    {
      let mut starts = vec![0];
      let returns = |i: &Instruction| matches!(i.op, Op::Fallback | Op::VmCall | Op::CallFlat);
      for (pc, _) in flow.code.iter().enumerate().filter(|(_, i)| returns(i)) {
        starts.extend(
          usize::try_from(entries[pc + 1])
            .ok()
            .filter(|_| entries[pc + 1] != u32::MAX),
        );
      }
      let bounds = super::verify::Bounds {
        frame,
        mesh,
        starts: &starts,
        ir: &flow.code,
      };
      super::verify::verify(&program, 0, &bounds);
    }
    if crate::SMALL {
      program.shrink();
    }
    Framed {
      program,
      entries,
      frame,
      mesh,
    }
  }

  /// The register instruction the flow's instruction `pc` starts at.
  #[inline]
  pub(crate) fn entry(&self, pc: usize) -> usize {
    if pc == 0 {
      return 0;
    }
    let entry = self.entries[pc];
    debug_assert!(entry != u32::MAX, "the engine enters where the code let it");
    entry as usize
  }
}

/// Whether a body's arguments are where calls put them: its first slots, the
/// input after the parameters.
pub(crate) fn takes_arguments_first(body: &CompiledFunction) -> bool {
  let mut slots = body.param_slots.iter().chain([&body.input_slot]);
  slots.by_ref().enumerate().all(|(i, slot)| i == *slot)
}

impl Program {
  /// Whose code an instruction is.
  #[inline]
  pub(crate) fn home(&self, at: &At) -> Home {
    match at.body {
      0 => self.first.expect("a program has a body"),
      body => self.others[body as usize - 1],
    }
  }

  fn add_home(&mut self, home: Home) -> u32 {
    if self.first.is_none() {
      self.first = Some(home);
      return 0;
    }
    self.others.push(home);
    self.others.len() as u32
  }

  pub(crate) fn clear(&mut self) {
    self.first = None;
    self.others.clear();
    self.code.clear();
    self.at.clear();
    self.consts.clear();
    self.sites.clear();
    self.lists.clear();
  }

  /// Gives back what no code is in.
  pub(crate) fn shrink(&mut self) {
    self.code.shrink_to_fit();
    self.at.shrink_to_fit();
    self.consts.shrink_to_fit();
    self.sites.shrink_to_fit();
    self.lists.shrink_to_fit();
  }

  /// Adds the code of a function's body as body `index`.
  pub(crate) fn add(&mut self, body: &CompiledFunction, index: usize) -> Added {
    debug_assert!(takes_arguments_first(body));
    let header = self.code.len();
    self.code.push(Ins {
      code: Code::Body,
      x: 0,
      fuel: 0,
      a: 0,
      b: index as u32,
      c: 0,
    });
    self.at.push(At {
      pc: 0,
      body: index as u32,
      lead: 0,
      tail: 0,
    });
    let mut t = Translator::new(&body.flow, body.frame(), Some(body), self);
    t.translate();
    let (reach, mesh, calls) = (t.reach, t.mesh, std::mem::take(&mut t.calls));
    drop(t);
    self.code[header].a = place(FRAME, reach);
    self.code[header].c = self.at[header + 1].tail.into();
    #[cfg(any(debug_assertions, feature = "output-checks"))]
    super::verify::verify(
      self,
      header + 1,
      &super::verify::Bounds {
        frame: reach,
        mesh,
        starts: &[header + 1],
        ir: &body.flow.code,
      },
    );
    Added {
      entry: header + 1,
      reach,
      mesh,
      calls,
    }
  }

  /// The code as text, one instruction a line (`examples/dump_code.rs`).
  pub(crate) fn dump(&self) -> Vec<String> {
    let show = |r: Ref| match r & KIND_MASK {
      FRAME => format!("{}", r / 32),
      MESH => format!("mesh{}", r / 32),
      CONST => self
        .consts
        .get((r / 32) as usize)
        .map_or("?".into(), Var::to_string),
      _ => "-".into(),
    };
    let relative = |i: usize, by: u32| (i as i64 + i64::from(by as i32) / 16).to_string();
    let line = |(i, (ins, at)): (usize, (&Ins, &At))| {
      let (b, c) = match plain(ins.code) {
        Code::Call => (relative(i, ins.b), show(ins.c)),
        Code::AddIntI | Code::MulIntI | Code::ModIntI => (show(ins.b), (ins.c as i32).to_string()),
        code if jumps(code) => {
          let b = match code {
            Code::LessIntI
            | Code::LessEqualIntI
            | Code::MoreIntI
            | Code::MoreEqualIntI
            | Code::EqualIntI
            | Code::NotEqualIntI => (ins.b as i32).to_string(),
            _ => show(ins.b),
          };
          (b, format!("-> {}", relative(i, ins.c)))
        }
        _ => (show(ins.b), show(ins.c)),
      };
      format!(
        "{i:4} {:?} {} {b} {c}  (x {} fuel {}, {} {}, for {})",
        ins.code,
        show(ins.a),
        ins.x,
        ins.fuel,
        at.lead,
        at.tail,
        at.pc
      )
    };
    self
      .code
      .iter()
      .zip(&self.at)
      .enumerate()
      .map(line)
      .collect()
  }
}

pub(crate) fn jumps(code: Code) -> bool {
  (code as u8) >= Code::LessIntI as u8 && (code as u8) <= Code::NotEqualIntIC as u8
}

/// Whether the instruction leaves the Int it made in the loop's register too
/// (`vm::execute`'s `made`), and nothing else can have it there when the
/// next one runs.
pub(crate) fn makes_int(code: Code) -> bool {
  use Code::*;
  matches!(code, AddInt | AddIntI | SubInt | MulInt | MulIntI | ModIntI)
    || chain(code).is_some_and(makes_int)
}

/// Of an instruction that reads the Int the one before it made from the
/// loop's register: the one that reads it from its slot.
#[inline]
pub(crate) fn chain(code: Code) -> Option<Code> {
  Some(match code {
    Code::AddIntC => Code::AddInt,
    Code::AddIntIC => Code::AddIntI,
    Code::SubIntC => Code::SubInt,
    Code::MulIntC => Code::MulInt,
    Code::MulIntIC => Code::MulIntI,
    Code::ModIntIC => Code::ModIntI,
    Code::LessIntIC => Code::LessIntI,
    Code::LessEqualIntIC => Code::LessEqualIntI,
    Code::MoreIntIC => Code::MoreIntI,
    Code::MoreEqualIntIC => Code::MoreEqualIntI,
    Code::EqualIntIC => Code::EqualIntI,
    Code::NotEqualIntIC => Code::NotEqualIntI,
    _ => return None,
  })
}

/// The instruction as it is without the loop's register, or the call after
/// it.
pub(crate) fn plain(code: Code) -> Code {
  match code {
    Code::AddIntICall | Code::AddIntILoop => Code::AddIntI,
    Code::IncLoop => Code::Inc,
    code => chain(code).unwrap_or(code),
  }
}

/// The other way round.
fn chained(code: Code) -> Option<Code> {
  Some(match code {
    Code::AddInt => Code::AddIntC,
    Code::AddIntI => Code::AddIntIC,
    Code::SubInt => Code::SubIntC,
    Code::MulInt => Code::MulIntC,
    Code::MulIntI => Code::MulIntIC,
    Code::ModIntI => Code::ModIntIC,
    Code::LessIntI => Code::LessIntIC,
    Code::LessEqualIntI => Code::LessEqualIntIC,
    Code::MoreIntI => Code::MoreIntIC,
    Code::MoreEqualIntI => Code::MoreEqualIntIC,
    Code::EqualIntI => Code::EqualIntIC,
    Code::NotEqualIntI => Code::NotEqualIntIC,
    _ => return None,
  })
}

/// What an instruction owes a meter that limits values (docs/run-limits.md
/// §2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
  not(any(debug_assertions, feature = "output-checks")),
  allow(
    dead_code,
    reason = "asked of every new instruction, read by the checks"
  )
)]
pub(crate) enum Audit {
  /// Nothing: what it allocates and reads is of a fixed size, or was paid for
  /// when it was made.
  Fixed,
  /// Something, unless what it finds owns no storage: `vm::slow` charges it
  /// before it is done. The loop leaves it to that, or, in a simple case,
  /// charges the same by itself (`vm::counted`).
  Counts,
  /// The same, for looking up a long key.
  CountsKey,
}

/// A new instruction is asked for here; builds with output checks see to it
/// that the loop does not do one that counts (`vm::owes`).
#[cfg_attr(
  not(any(debug_assertions, feature = "output-checks")),
  allow(dead_code, reason = "as `Audit`")
)]
pub(crate) fn audit(code: Code) -> Audit {
  match code {
    Code::CopySlot
    | Code::AddInt
    | Code::AddIntI
    | Code::AddIntILoop
    | Code::IncLoop
    | Code::TakeSlot
    | Code::AddIntICall
    | Code::LessIntI
    | Code::LessEqualIntI
    | Code::MoreIntI
    | Code::MoreEqualIntI
    | Code::NotEqualIntI
    | Code::LessInt
    | Code::LessEqualInt
    | Code::MoreInt
    | Code::MoreEqualInt
    | Code::EqualIntI
    | Code::LoopBackInt
    | Code::LoopBack
    | Code::LessFloat
    | Code::LessEqualFloat
    | Code::MoreFloat
    | Code::MoreEqualFloat
    | Code::LessFloatK
    | Code::LessEqualFloatK
    | Code::MoreFloatK
    | Code::MoreEqualFloatK
    | Code::JumpCompare
    | Code::JumpTrue
    | Code::JumpFalse
    | Code::Jump
    | Code::LoopTest
    | Code::LessIntIC
    | Code::LessEqualIntIC
    | Code::MoreIntIC
    | Code::MoreEqualIntIC
    | Code::EqualIntIC
    | Code::NotEqualIntIC
    | Code::AddIntC
    | Code::AddIntIC
    | Code::SubIntC
    | Code::MulIntC
    | Code::MulIntIC
    | Code::ModIntIC
    | Code::Inc
    | Code::Copy
    | Code::Assign
    | Code::Move
    | Code::Drop
    | Code::Lend
    | Code::Nop
    | Code::SubInt
    | Code::MulInt
    | Code::MulIntI
    | Code::ModIntI
    | Code::AddFloat
    | Code::AddFloatK
    | Code::SubFloat
    | Code::MulFloat
    | Code::MulFloatK
    | Code::DivFloat
    | Code::AddFloat4
    | Code::Arith
    | Code::ArithRest
    | Code::Compare
    | Code::TakeSlotLent
    | Code::Element
    | Code::Site
    | Code::Body
    | Code::End
    | Code::Stop => Audit::Fixed,
    // The stack is paid for where it grows (`Meter::flat_stack`), and many
    // slots to release where they are (`Meter::releases`).
    Code::Call | Code::CallOut | Code::Return | Code::ReturnAny => Audit::Fixed,
    Code::Take | Code::TakeLent => Audit::CountsKey,
    Code::SetSlot
    | Code::SetKey
    | Code::Push
    | Code::Append
    | Code::JumpEqual
    | Code::Equal
    | Code::Assert
    | Code::ToInt
    | Code::ToFloat
    | Code::ToText
    | Code::Count
    | Code::Expect
    | Code::Leaf
    | Code::Generic
    | Code::Make
    | Code::Text => Audit::Counts,
  }
}

/// Nothing after it runs unless something jumps there.
fn ends(code: Code) -> bool {
  matches!(
    code,
    Code::Jump | Code::Return | Code::ReturnAny | Code::End | Code::Stop
  )
}

/// Where the value the accumulator would hold is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Loc {
  /// Nothing reads it any more.
  Dead,
  /// The frame's temporary.
  Temp,
  Slot(u32),
  Mesh(u32),
  /// The constant of the flow's instruction with this index.
  Const(u32),
}

/// What is known before an instruction. The temporary may hold something to
/// release only when `owned`, and then the value is there or dead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct State {
  loc: Loc,
  owned: bool,
}

impl State {
  /// The value is there, and the temporary owns nothing.
  fn at(loc: Loc) -> State {
    State { loc, owned: false }
  }
}

const FRESH: State = State {
  loc: Loc::Temp,
  owned: true,
};

/// What is known of an instruction of the flow.
#[derive(Clone, Copy)]
struct Point {
  /// Something jumps here, or the engine comes back.
  arrives: bool,
  /// The value is read from here on.
  live: bool,
  /// The earliest and the latest instruction something arrives from: 0 and
  /// the greatest number, from the engine.
  from: u32,
  until: u32,
  /// A later instruction jumps back here.
  again: bool,
  /// Not translated: nothing reads the slot it sets, or a constructor keeps
  /// the entry it is part of reading.
  skipped: bool,
  /// Before it; `None` when nothing gets here.
  state: Option<State>,
  /// Where its code starts, if something arrives.
  label: u32,
  /// The place of its constant, once used.
  constant: Ref,
}

/// What this code does with a slot.
#[derive(Clone, Copy, Default)]
struct Use {
  /// It only ever holds values with nothing to release.
  plain: bool,
  /// Only instructions here read or write it.
  private: bool,
  sets: u32,
  /// Its last write, and its last read, by instruction.
  set_at: u32,
  read_at: u32,
  reads: u32,
  /// It is only another name for what is there, wherever it is read.
  alias: Option<Loc>,
}

struct Translator<'a> {
  flow: &'a CompiledFlow,
  ir: &'a [Instruction],
  /// The temporary's slot: the frame's last.
  temp: usize,
  /// For code on the flat stack: the function.
  body: Option<&'a CompiledFunction>,
  /// By instruction, and the end.
  points: Vec<Point>,
  /// By slot.
  uses: Vec<Use>,
  /// By instruction here, from `start` on.
  costs: Vec<Cost>,
  /// `literal`.
  literal: bool,
  /// A state changed in this pass.
  changed: bool,
  emitting: bool,
  /// Where the code goes, after what is there: from `start` on.
  out: &'a mut Program,
  start: usize,
  /// `At::body`.
  home: u32,
  /// The instruction that reads a loan in the temporary (`lends`).
  lent: usize,
  /// The list of slots a return releases, once made.
  releases: Option<u32>,
  /// `Added::calls`.
  calls: Vec<(usize, usize)>,
  /// Where the code after the last label starts.
  block: usize,
  /// Units of instructions that have none here, for the next.
  pending: u32,
  /// Units since the last place the fuel was looked at.
  straight: u32,
  /// Conversions a conditional jump needs on its way: the jump, the flow's,
  /// the state it leaves with, and where it goes.
  detours: Vec<(usize, usize, State, u32)>,
  reach: usize,
  mesh: usize,
}

/// A straight line no longer than this between two looks at the fuel, so
/// that what is held back for it stays small.
const STRAIGHT: u32 = 4096;

thread_local! {
  static LITERAL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Flows this thread translates from now on, when they first run, get code
/// that does the flow's instructions one by one, each paid for by itself:
/// nothing joined, skipped, moved or turned round. What tests compare the
/// usual code with.
pub(crate) fn literal(on: bool) {
  LITERAL.set(on);
}

/// The buffers of a translation, kept by the thread between two.
#[derive(Default)]
struct Scratch {
  points: Vec<Point>,
  uses: Vec<Use>,
  costs: Vec<Cost>,
}

thread_local! {
  static SCRATCH: std::cell::Cell<Scratch> = const {
    std::cell::Cell::new(Scratch { points: Vec::new(), uses: Vec::new(), costs: Vec::new() })
  };
}

impl Drop for Translator<'_> {
  fn drop(&mut self) {
    // Not the ones of an unusually long flow.
    const KEPT: usize = if crate::SMALL { 0 } else { 1 << 14 };
    if self.points.capacity() <= KEPT && self.uses.capacity() <= KEPT {
      SCRATCH.set(Scratch {
        points: std::mem::take(&mut self.points),
        uses: std::mem::take(&mut self.uses),
        costs: std::mem::take(&mut self.costs),
      });
    }
  }
}

impl<'a> Translator<'a> {
  fn new(
    flow: &'a CompiledFlow,
    frame: usize,
    body: Option<&'a CompiledFunction>,
    out: &'a mut Program,
  ) -> Translator<'a> {
    let ir = &flow.code[..];
    let Scratch {
      mut points,
      mut uses,
      mut costs,
    } = SCRATCH.take();
    costs.clear();
    uses.clear();
    uses.resize(frame, Use::default());
    uses[frame - 1].plain = true;
    match body {
      Some(body) => {
        for (slot, used) in uses[..frame - 1].iter_mut().enumerate() {
          used.plain = body.locals.slot_type(slot).is_scalar();
        }
      }
      None => {
        // A slot's type is on every write to it.
        for i in ir {
          match i.op {
            Op::Set(Binding::Local(s), kind, _) if s < frame => uses[s].plain = kind != Kind::Any,
            Op::LoopTest(Binding::Local(s), _) if s < frame => uses[s].plain = true,
            _ => {}
          }
        }
      }
    }
    let point = Point {
      arrives: false,
      live: false,
      from: u32::MAX,
      until: 0,
      again: false,
      skipped: false,
      state: None,
      label: u32::MAX,
      constant: NOTHING,
    };
    points.clear();
    points.resize(ir.len() + 1, point);
    for (pc, i) in ir.iter().enumerate() {
      if let Some(target) = i.jump_target() {
        let point = &mut points[target as usize];
        (point.arrives, point.from) = (true, point.from.min(pc as u32));
        point.until = point.until.max(pc as u32);
        point.again |= target as usize <= pc;
      }
      let returns = match i.op {
        Op::Fallback => true,
        Op::VmCall | Op::CallFlat => body.is_none(),
        _ => false,
      };
      if returns {
        let point = &mut points[pc + 1];
        (point.arrives, point.from, point.until) = (true, 0, u32::MAX);
      }
    }
    Translator {
      flow,
      ir,
      temp: frame - 1,
      body,
      points,
      uses,
      literal: LITERAL.get(),
      changed: false,
      emitting: false,
      home: out.add_home(Home {
        ir: ir.as_ptr(),
        frame: frame as u32,
      }),
      costs,
      start: out.code.len(),
      block: out.code.len(),
      out,
      lent: usize::MAX,
      releases: None,
      calls: Vec::new(),
      pending: 0,
      straight: 0,
      detours: Vec::new(),
      reach: frame,
      mesh: 0,
    }
  }

  fn translate(&mut self) {
    // Loads mostly need no code of their own.
    let loads = |i: &&Instruction| matches!(i.op, Op::Const(_) | Op::Get(_) | Op::Pass);
    let likely = self.ir.len() - self.ir.iter().filter(loads).count() + 2;
    self.out.code.reserve(likely);
    self.out.at.reserve(likely);
    self.plan();
    // A call leaves the input in its slot; the engine, in the temporary.
    self.points[0].state = Some(match self.body {
      Some(body) => State::at(Loc::Slot(body.input_slot as u32)),
      None => FRESH,
    });
    for (pc, i) in self.ir.iter().enumerate() {
      let returns = match i.op {
        Op::Fallback => true,
        Op::VmCall | Op::CallFlat => self.body.is_none(),
        _ => false,
      };
      if returns {
        self.join(pc as u32 + 1, FRESH);
      }
    }
    self.points[0].label = self.start as u32;
    loop {
      self.changed = false;
      self.pass();
      if !self.changed {
        break;
      }
    }
    self.emitting = true;
    self.pass();
    self.detour();
    self.rotate();
    self.gather_calls();
    self.price();
    self.join_pairs();
  }

  /// `Framed::entries`, for code the engine comes back to.
  fn entries(&self) -> Vec<u32> {
    let returns = |i: &Instruction| matches!(i.op, Op::Fallback | Op::VmCall | Op::CallFlat);
    if !self.ir.iter().any(returns) {
      return Vec::new();
    }
    self.points.iter().map(|p| p.label).collect()
  }

  /// Whether the value is read at or after each instruction before another
  /// replaces it.
  fn liveness(&mut self) {
    self.points[self.ir.len()].live = true;
    loop {
      let mut changed = false;
      for (pc, i) in self.ir.iter().enumerate().rev() {
        let now = match i.op {
          Op::Jump(t) => self.points[t as usize].live,
          _ if self.points[pc].skipped => self.points[pc + 1].live,
          Op::Pass | Op::Clear(_) => self.points[pc + 1].live,
          Op::LoopTest(_, t) => self.points[pc + 1].live || self.points[t as usize].live,
          Op::VmCall | Op::CallFlat => !self.call(pc).def().ignores_input(),
          // It only reuses what the value holds.
          Op::SeqMake(_) | Op::TableMake(..) => false,
          _ => !i.ignores_accumulator(),
        };
        if now != self.points[pc].live {
          self.points[pc].live = now;
          changed = true;
        }
      }
      if !changed {
        return;
      }
    }
  }

  /// Every slot instruction `pc` reads, or writes other than by setting it.
  fn each_read(&self, pc: usize, f: &mut dyn FnMut(usize)) {
    let ir = self.ir;
    match &ir[pc].op {
      Op::Set(..) | Op::Clear(_) => {}
      Op::VmCall | Op::CallFlat => {
        for argument in &self.call(pc).args {
          if let Operand::Bound(Binding::Local(slot)) = argument {
            f(*slot);
          }
        }
      }
      _ => ir[pc].visit_locals(f),
    }
  }

  /// What need not be translated, before anything is.
  fn plan(&mut self) {
    if self.literal {
      return self.liveness();
    }
    let ir = self.ir;
    let mut uses = std::mem::take(&mut self.uses);
    for (pc, i) in ir.iter().enumerate() {
      match i.op {
        Op::Set(Binding::Local(slot), _, private) => {
          let u = &mut uses[slot];
          u.private = private && (u.private || u.sets == 0);
          (u.sets, u.set_at) = (u.sets + 1, pc as u32);
        }
        _ => self.each_read(pc, &mut |slot| {
          let u = &mut uses[slot];
          (u.reads, u.read_at) = (u.reads + 1, pc as u32);
        }),
      }
    }
    for (pc, i) in ir.iter().enumerate() {
      let mut escapes = |slot: usize| uses[slot].private = false;
      match &i.op {
        // Written in place, or read by the flow's own instruction.
        Op::Inc(_)
        | Op::LoopTest(..)
        | Op::Push(_)
        | Op::Append(_)
        | Op::SetSlot(..)
        | Op::SetKey(_)
        | Op::Element(..)
        | Op::EntryKey(_)
        | Op::Rebuild(..) => i.visit_locals(&mut escapes),
        // The engine reads the arguments from the frame if it makes the call.
        Op::VmCall | Op::CallFlat if self.body.is_none() => self.each_read(pc, &mut escapes),
        _ => {}
      }
    }
    // Values nothing reads, and what only they needed.
    loop {
      self.liveness();
      let mut again = false;
      for pc in (0..ir.len()).rev() {
        if self.points[pc].skipped {
          self.points[pc].live = self.points[pc + 1].live;
          continue;
        }
        match ir[pc].op {
          Op::Get(Binding::Local(slot)) if !self.points[pc + 1].live => {
            self.points[pc].skipped = true;
            self.points[pc].live = false;
            uses[slot].reads -= 1;
          }
          Op::Set(Binding::Local(slot), ..) if uses[slot].private && uses[slot].reads == 0 => {
            self.points[pc].skipped = true;
            self.points[pc].live = self.points[pc + 1].live;
            again = true;
          }
          _ => {}
        }
      }
      if !again {
        break;
      }
    }
    self.uses = uses;
    for (pc, i) in ir.iter().enumerate() {
      if let (Op::TableMake(_, operands), Some(slot)) = (&i.op, self.sets(pc)) {
        self.keep_entries(pc, slot, operands);
      }
    }
    self.liveness();
  }

  /// A table made from entries of the one it replaces (`{a: x b: s.b} |
  /// Update(s)`): those stay where they are, neither read nor written.
  fn keep_entries(&mut self, pc: usize, table: usize, operands: &[Operand]) {
    let ir = self.ir;
    for (index, operand) in operands.iter().enumerate() {
      let Operand::Bound(Binding::Local(entry)) = operand else {
        continue;
      };
      let Use {
        private,
        sets,
        set_at,
        reads,
        ..
      } = self.uses[*entry];
      let set = set_at as usize;
      if !private || sets != 1 || reads != 1 || set < 2 || set > pc {
        continue;
      }
      let reads_it = matches!(ir[set - 1].op, Op::TakeSlot(i, _) if i == index)
        && matches!(ir[set - 2].op, Op::Get(Binding::Local(s)) if s == table);
      if reads_it
        && !self.points[set + 1].live
        && !(set - 1..=set).any(|p| self.points[p].arrives)
        && self.unchanged(Loc::Slot(table as u32), set - 2, pc)
      {
        for p in set - 2..=set {
          self.points[p].skipped = true;
        }
      }
    }
  }

  /// Whether what is at `loc` after instruction `from` is still there
  /// before `to` runs, and `from` ran before it, whichever way it got there.
  /// Looks no further than a few hundred instructions.
  fn unchanged(&self, loc: Loc, from: usize, to: usize) -> bool {
    let slot = match loc {
      Loc::Slot(slot) if (slot as usize) < self.temp => slot as usize,
      Loc::Const(_) => usize::MAX,
      _ => return false,
    };
    let argument = self.body.is_some_and(|b| slot <= b.input_slot);
    let private = slot == usize::MAX || argument || self.uses[slot].private;
    to >= from
      && to - from <= 256
      && (from + 1..=to).all(|pc| {
        let i = &self.ir[pc];
        let writes = match i.op {
          Op::Set(Binding::Local(s), ..)
          | Op::Inc(Binding::Local(s))
          | Op::LoopTest(Binding::Local(s), _)
          | Op::Push(Binding::Local(s))
          | Op::Append(Binding::Local(s))
          | Op::SetSlot(Binding::Local(s), _)
          | Op::Clear(Binding::Local(s)) => s == slot,
          Op::SetKey(ref at) => at.0 == Binding::Local(slot),
          Op::Leaf(..) => !private && i.may_mention_any(),
          _ => false,
        };
        (!writes || pc == to && !matches!(i.op, Op::Clear(_)))
          && self.points[pc].from as usize >= from
      })
  }

  /// Whether a slot set now, with the value at `loc`, is only another name
  /// for it until its last read.
  fn aliases(&self, slot: usize, pc: usize, loc: Loc) -> bool {
    let u = &self.uses[slot];
    u.private
      && u.sets == 1
      && (u.read_at as usize) > pc
      && self.unchanged(loc, pc, u.read_at as usize)
  }

  fn alias(&self, slot: usize) -> Option<Loc> {
    self.uses[slot].alias
  }

  fn call(&self, pc: usize) -> &'a CallCompiled {
    match self.flow.nodes[self.flow.node_at(pc)].control() {
      Some(Control::Call(call)) => call,
      _ => unreachable!("a call site"),
    }
  }

  /// One pass over the code: states only, or (`emitting`) the code too.
  fn pass(&mut self) {
    let mut pc = 0;
    while pc < self.ir.len() {
      let Some(state) = self.points[pc].state else {
        // Never reached.
        pc += 1;
        continue;
      };
      if self.emitting && self.points[pc].arrives {
        self.arrive(pc);
      }
      pc = self.instruction(pc, state);
    }
    if self.emitting
      && let Some(state) = self.points[pc].state
    {
      self.arrive(pc);
      self.end(pc, state);
    }
  }

  /// The code for `pc` starts here, and may be jumped to.
  fn arrive(&mut self, pc: usize) {
    self.settle(pc);
    self.points[pc].label = self.out.code.len() as u32;
    self.block = self.out.code.len();
  }

  /// Units waiting for an instruction get one before a place that is also
  /// reached another way: the one before, on the way that falls through.
  fn settle(&mut self, pc: usize) {
    if self.pending == 0 {
      return;
    }
    self.straight += self.pending;
    match self.costs.last_mut() {
      Some(last)
        if self.out.code.len() > self.block
          && !ends(self.out.code.last().expect("parallel").code)
          && last.through as u32 + self.pending <= STRAIGHT =>
      {
        last.through += self.pending as u16;
        self.pending = 0;
      }
      _ => {
        self.straight -= self.pending;
        self.emit(pc, Code::Nop, 0, 0, 0, 0);
      }
    }
  }

  /// `state` reaches instruction `to`.
  fn join(&mut self, to: u32, mut state: State) -> State {
    let to = to as usize;
    if !self.points[to].live {
      state.loc = Loc::Dead;
    }
    let joined = match self.points[to].state {
      None => state,
      Some(before) if before.loc == state.loc => State {
        loc: before.loc,
        owned: before.owned || state.owned,
      },
      // Both ways put it in the temporary.
      Some(before) => State {
        loc: Loc::Temp,
        owned: self.owns(before) || self.owns(state),
      },
    };
    if self.points[to].state != Some(joined) {
      debug_assert!(!self.emitting, "states are settled");
      self.points[to].state = Some(joined);
      self.changed = true;
    }
    joined
  }

  /// Whether the temporary may own the value once it is there.
  fn owns(&self, state: State) -> bool {
    match state.loc {
      Loc::Dead | Loc::Temp => state.owned,
      Loc::Slot(i) => !self.uses.get(i as usize).is_some_and(|u| u.plain),
      Loc::Mesh(_) => true,
      Loc::Const(pc) => !matches!(&self.ir[pc as usize].op, Op::Const(v) if v.is_plain()),
    }
  }

  /// Whether going to `to` from `state` first moves the value.
  fn converts(&self, to: u32, state: State) -> bool {
    self.points[to as usize]
      .state
      .is_some_and(|s| s.loc == Loc::Temp)
      && self.points[to as usize].live
      && state.loc != Loc::Temp
  }

  /// On the way to `to`: the value goes where it is expected.
  fn go(&mut self, pc: usize, to: u32, state: State) {
    self.join(to, state);
    if self.emitting && self.converts(to, state) {
      let from = self.source(state.loc);
      self.free(pc, Code::Copy, 0, self.temp_ref(), from, 0);
    }
  }

  fn temp_ref(&self) -> Ref {
    place(FRAME, self.temp)
  }

  fn slot(&mut self, index: usize) -> Ref {
    assert!(index < self.temp, "a binding outside its frame");
    place(FRAME, index)
  }

  /// A slot to read, or to change in place.
  fn binding(&mut self, b: Binding) -> Ref {
    match b {
      Binding::Local(i) => match self.alias(i) {
        Some(loc) => self.source(loc),
        None => self.slot(i),
      },
      Binding::Mesh(i) => {
        self.mesh = self.mesh.max(i + 1);
        place(MESH, i)
      }
    }
  }

  fn constant(&mut self, pc: u32, v: &Var) -> Ref {
    if !self.emitting {
      return CONST;
    }
    if self.points[pc as usize].constant == NOTHING {
      self.points[pc as usize].constant = self.new_constant(v.clone());
    }
    self.points[pc as usize].constant
  }

  fn new_constant(&mut self, v: Var) -> Ref {
    if !self.emitting {
      return CONST;
    }
    if self.out.consts.is_empty() {
      self.out.consts.reserve_exact(1);
    }
    self.out.consts.push(v);
    place(CONST, self.out.consts.len() - 1)
  }

  /// The constant an operand is, by itself or by another name.
  fn literal(&self, o: &'a Operand) -> Option<&'a Var> {
    match o {
      Operand::Const(v) => Some(v),
      Operand::Bound(Binding::Local(i)) => match self.alias(*i)? {
        Loc::Const(pc) => match &self.ir[pc as usize].op {
          Op::Const(v) => Some(v),
          _ => None,
        },
        _ => None,
      },
      Operand::Bound(_) => None,
    }
  }

  /// `operand`, for a number of this kind: an Int constant used with a
  /// Float is the Float it counts as.
  fn number(&mut self, pc: usize, o: &'a Operand, kind: Kind) -> Ref {
    match self.literal(o) {
      Some(v @ Var::Int(n)) if kind == Kind::Float && counts_as_float(v) => {
        self.new_constant(Var::Float(*n as f64))
      }
      _ => self.operand(pc, o),
    }
  }

  fn operand(&mut self, pc: usize, o: &Operand) -> Ref {
    match o {
      Operand::Const(v) => self.constant(pc as u32, v),
      Operand::Bound(b) => self.binding(*b),
    }
  }

  fn source(&mut self, loc: Loc) -> Ref {
    match loc {
      Loc::Dead => NOTHING,
      Loc::Temp => self.temp_ref(),
      // Past the frame: an argument of a call, already in its place.
      Loc::Slot(i) => place(FRAME, i as usize),
      Loc::Mesh(i) => self.binding(Binding::Mesh(i as usize)),
      Loc::Const(pc) => {
        let Op::Const(v) = &self.ir[pc as usize].op else {
          unreachable!("a constant's instruction")
        };
        self.constant(pc, v)
      }
    }
  }

  /// An instruction that costs nothing: a move between places.
  fn free(&mut self, pc: usize, code: Code, x: u8, a: u32, b: u32, c: u32) {
    let code = match code {
      Code::Copy if b & KIND_MASK == FRAME => Code::CopySlot,
      code => code,
    };
    if self.emitting {
      self.out.code.push(Ins {
        code,
        x,
        fuel: 0,
        a,
        b,
        c,
      });
      self.out.at.push(At {
        pc: pc as u32,
        body: self.home,
        lead: 0,
        tail: 0,
      });
      self.costs.push(Cost::default());
    }
  }

  /// The instruction for the flow's instruction `pc`, whose unit the caller
  /// counted in `pending`.
  fn emit(&mut self, pc: usize, code: Code, x: u8, a: u32, b: u32, c: u32) {
    if !self.emitting {
      return;
    }
    if self.straight + self.pending > STRAIGHT {
      // A jump to the next instruction: the fuel is looked at.
      let next = (self.out.code.len() as u32 + 1) | HERE;
      self.free(pc, Code::Jump, 0, 0, 0, next);
      self.straight = 0;
    }
    let code = self.chained(code, a, b);
    self.free(pc, code, x, a, b, c);
    let cost = u16::try_from(self.pending).expect("a straight line is short");
    let at = self.costs.last_mut().expect("just pushed");
    (at.lead, at.through, at.taken) = (cost, cost, cost);
    self.straight += self.pending;
    self.pending = 0;
    if ends(code) {
      self.straight = 0;
    }
  }

  /// `code`, or, when the instruction just before made the Int it reads, and
  /// nothing else gets here, the form of it that has it already.
  fn chained(&self, code: Code, a: u32, b: u32) -> Code {
    let Some(chained) = chained(code) else {
      return code;
    };
    let reads = if jumps(code) { a } else { b };
    match self.out.code.last() {
      Some(last)
        if !self.literal
          && self.out.code.len() > self.block
          && makes_int(last.code)
          && last.a == reads =>
      {
        chained
      }
      _ => code,
    }
  }

  /// One more unit for the instruction just emitted, spent after it did
  /// what can fail.
  fn trailing(&mut self) {
    if self.emitting {
      self.costs.last_mut().expect("an instruction").through += 1;
      self.straight += 1;
    }
  }

  /// The next instruction sets a local, and nothing else reaches it: the
  /// slot, for this one's result.
  fn sets(&self, pc: usize) -> Option<usize> {
    if self.literal || self.points[pc + 1].arrives || self.points[pc + 1].skipped {
      return None;
    }
    match self.ir.get(pc + 1)?.op {
      Op::Set(Binding::Local(i), ..) => Some(i),
      _ => None,
    }
  }

  /// The instruction after `pc`, if it reads the value and is done with it,
  /// changing nothing before: a comparison, or a read of an entry.
  fn reads_loan(&self, pc: usize) -> Option<usize> {
    if self.literal {
      return None;
    }
    let mut next = pc + 1;
    while !self.points[next].arrives && self.points[next].skipped {
      next += 1;
    }
    let reads = !self.points[next].arrives
      && match self.ir.get(next)?.op {
        Op::Take(..) | Op::TakeSlot(..) => true,
        Op::Equal(..) => self.read_by_jump(next).is_some(),
        Op::Assert(..) => !self.points[next + 1].live,
        Op::Count => true,
        Op::Leaf(ref leaf, _) => {
          matches!(leaf.convert, Some(Convert::Int | Convert::Float))
        }
        _ => false,
      };
    reads.then_some(next)
  }

  /// The slot of the next call's input, when the next instruction is a call
  /// of the flat stack and nothing else reaches it.
  fn feeds(&self, pc: usize) -> Option<usize> {
    if self.literal || self.body.is_none() || self.points[pc + 1].arrives {
      return None;
    }
    match self.ir.get(pc + 1)?.op {
      Op::VmCall | Op::CallFlat => {
        let call = self.call(pc + 1);
        (!call.def().ignores_input()).then(|| self.temp + 1 + call.args.len())
      }
      _ => None,
    }
  }

  /// Where a result that owns nothing goes: its slot, and how many
  /// instructions that covers.
  fn plain_target(&self, pc: usize) -> (usize, usize) {
    if let Some(slot) = self.feeds(pc) {
      return (slot, 1);
    }
    match self.sets(pc) {
      Some(slot) if self.uses[slot].plain => (slot, 2),
      _ => (self.temp, 1),
    }
  }

  /// Where any result goes, for an instruction that releases what is there.
  fn any_target(&self, pc: usize) -> (usize, usize) {
    match self.sets(pc) {
      Some(slot) => (slot, 2),
      None => (self.temp, 1),
    }
  }

  fn loc_of(&self, slot: usize) -> Loc {
    if slot == self.temp {
      Loc::Temp
    } else {
      Loc::Slot(slot as u32)
    }
  }

  /// The temporary's value has no reader: released now, so that what it
  /// shares is uniquely owned again.
  fn release(&mut self, pc: usize, state: State) {
    if state.owned {
      self.free(pc, Code::Drop, 0, self.temp_ref(), 0, 0);
    }
  }

  fn done(&mut self, pc: usize, next: usize, state: State) -> usize {
    if next == pc + 2 {
      self.trailing();
    }
    self.go(pc, next as u32, state);
    next
  }

  /// A result with nothing to release, read from operands that were
  /// numbers or stay where they are.
  fn plain_result(&mut self, pc: usize, state: State, slot: usize, covers: usize) -> usize {
    // What the temporary held is still there when the result went
    // elsewhere.
    if slot != self.temp {
      self.release(pc, state);
    }
    self.done(pc, pc + covers, State::at(self.loc_of(slot)))
  }

  fn any_result(
    &mut self,
    pc: usize,
    state: State,
    slot: usize,
    covers: usize,
    kind: Kind,
  ) -> usize {
    if slot != self.temp {
      self.release(pc, state);
    }
    self.done(
      pc,
      pc + covers,
      State {
        loc: self.loc_of(slot),
        owned: slot == self.temp && kind == Kind::Any,
      },
    )
  }

  /// Translates instruction `pc`; returns the next one to.
  fn instruction(&mut self, pc: usize, state: State) -> usize {
    let ir = self.ir;
    let op = &ir[pc].op;
    self.pending += u32::from(self.emitting && !matches!(op, Op::Fallback));
    let next = pc + 1;
    if self.points[pc].skipped {
      return self.done(pc, next, state);
    }
    if self.literal && matches!(op, Op::Const(_) | Op::Get(_) | Op::Set(..) | Op::Pass) {
      // Paid for here, though it may need no code.
      self.emit(pc, Code::Nop, 0, 0, 0, 0);
    }
    match op {
      Op::Fallback => {
        let from = self.source(state.loc);
        self.release_unless(pc, state);
        let x = u8::from(from == self.temp_ref());
        self.emit(pc, Code::Stop, x, 0, from, pc as u32);
        next
      }
      Op::Const(_) => {
        self.release(pc, state);
        self.done(pc, next, State::at(Loc::Const(pc as u32)))
      }
      Op::Get(b) => {
        self.release(pc, state);
        let loc = match b {
          Binding::Local(i) => {
            self.slot(*i);
            self.alias(*i).unwrap_or(Loc::Slot(*i as u32))
          }
          Binding::Mesh(i) => Loc::Mesh(*i as u32),
        };
        self.done(pc, next, State { loc, owned: false })
      }
      Op::Set(b, ..) => {
        if let Binding::Local(i) = *b {
          let alias = self.aliases(i, pc, state.loc).then_some(state.loc);
          if self.uses[i].alias != alias {
            debug_assert!(!self.emitting, "aliases are settled");
            self.uses[i].alias = alias;
            self.changed = true;
          }
          if alias.is_some() {
            return self.done(pc, next, state);
          }
        }
        let to = self.binding(*b);
        let (loc, plain) = match *b {
          Binding::Local(i) => (Loc::Slot(i as u32), self.uses[i].plain),
          Binding::Mesh(i) => (Loc::Mesh(i as u32), false),
        };
        if state.loc != loc {
          let from = self.source(state.loc);
          let code = match state.loc {
            Loc::Temp if state.owned || !plain => Code::Move,
            _ if plain => Code::Copy,
            _ => Code::Assign,
          };
          self.emit(pc, code, 0, to, from, 0);
        }
        self.done(pc, next, State { loc, owned: false })
      }
      Op::Inc(b) => {
        self.release(pc, state);
        let to = self.binding(*b);
        self.emit(pc, Code::Inc, 0, to, 0, 0);
        let loc = match *b {
          Binding::Local(i) => Loc::Slot(i as u32),
          Binding::Mesh(i) => Loc::Mesh(i as u32),
        };
        self.done(pc, next, State { loc, owned: false })
      }
      Op::Pass => self.done(pc, next, state),
      Op::Jump(t) => {
        if *t as usize == ir.len() {
          self.end(pc, state);
          return next;
        }
        self.go(pc, *t, state);
        self.emit(pc, Code::Jump, 0, 0, 0, *t);
        next
      }
      Op::JumpIf(t) | Op::JumpIfNot(t) => {
        let from = self.source(state.loc);
        let code = if matches!(op, Op::JumpIf(_)) {
          Code::JumpTrue
        } else {
          Code::JumpFalse
        };
        self.emit(pc, code, 0, from, 0, *t);
        self.branch(pc, *t, state);
        self.done(pc, next, state)
      }
      Op::LoopTest(b, t) => {
        let counter = self.binding(*b);
        assert!(counter & KIND_MASK == FRAME, "a loop counts in a local");
        self.emit(pc, Code::LoopTest, 0, counter, 0, *t);
        self.branch(pc, *t, state);
        self.done(pc, next, state)
      }
      Op::Arith(op, rhs, kind) => {
        let b = self.source(state.loc);
        let c = self.number(pc, rhs, *kind);
        let (slot, covers) = self.plain_target(pc);
        self.reach = self.reach.max(slot + 1);
        let a = place(FRAME, slot);
        let (code, x, c) = arithmetic(*op, *kind, b, c, self.literal(rhs));
        self.emit(pc, code, x, a, b, c);
        // Numbers: whatever was in the temporary, it owns nothing now.
        let state = State {
          owned: false,
          ..state
        };
        self.plain_result(pc, state, slot, covers)
      }
      Op::Compare(cmp, rhs, kind) => {
        let a = self.source(state.loc);
        let b = self.number(pc, rhs, *kind);
        if let Some((flag, t)) = self.read_by_jump(pc) {
          let cmp = if flag { *cmp } else { cmp.negated() };
          let (code, x, b) = comparison(cmp, *kind, a, b, self.literal(rhs));
          return self.fused(pc, code, x, a, b, t, state);
        }
        let (slot, covers) = self.plain_target(pc);
        self.reach = self.reach.max(slot + 1);
        self.emit(pc, Code::Compare, *cmp as u8, place(FRAME, slot), a, b);
        let state = State {
          owned: false,
          ..state
        };
        self.plain_result(pc, state, slot, covers)
      }
      Op::Equal(negate, rhs) => {
        let a = self.source(state.loc);
        let b = self.operand(pc, rhs);
        if let Some((flag, t)) = self.read_by_jump(pc) {
          let equal = flag != *negate;
          let int = |r: Ref| r & KIND_MASK == FRAME;
          let (code, b) = match self.literal(rhs) {
            Some(Var::Int(n)) if int(a) && i32::try_from(*n).is_ok() => (
              if equal {
                Code::EqualIntI
              } else {
                Code::NotEqualIntI
              },
              *n as i32 as u32,
            ),
            _ => (Code::JumpEqual, b),
          };
          let borrowed = if self.lent == pc { BORROWED } else { 0 };
          return self.fused(pc, code, u8::from(equal) | borrowed, a, b, t, state);
        }
        let (slot, covers) = self.any_target(pc);
        self.emit(pc, Code::Equal, u8::from(*negate), place(FRAME, slot), a, b);
        self.any_result(pc, state, slot, covers, Kind::Plain)
      }
      Op::Assert(equal, rhs) => {
        let a = self.source(state.loc);
        let b = self.operand(pc, rhs);
        let borrowed = if self.lent == pc { BORROWED } else { 0 };
        self.emit(pc, Code::Assert, u8::from(*equal) | borrowed, a, b, 0);
        self.done(pc, next, state)
      }
      Op::Take(_, kind) | Op::TakeSlot(_, kind) => {
        let b = self.source(state.loc);
        let (slot, covers) = self.any_target(pc);
        let borrows = self.lent == pc;
        // Lent, if where it is taken from outlives the next instruction.
        let reader = self.reads_loan(pc).filter(|_| {
          slot == self.temp && *kind == Kind::Any && (borrows || state.loc != Loc::Temp)
        });
        let lends = reader.is_some();
        let x = if borrows { BORROWED } else { 0 } | if lends { LENDS } else { 0 };
        let (code, c) = match op {
          Op::Take(key, _) => {
            let key = self.operand(pc, key);
            (if x == 0 { Code::Take } else { Code::TakeLent }, key)
          }
          Op::TakeSlot(index, _) => {
            let index = u32::try_from(*index).expect("a table's keys fit u32");
            (
              if x == 0 {
                Code::TakeSlot
              } else {
                Code::TakeSlotLent
              },
              index,
            )
          }
          _ => unreachable!("matched above"),
        };
        self.emit(pc, code, x, place(FRAME, slot), b, c);
        if let Some(reader) = reader {
          self.lent = reader;
          let loc = Loc::Temp;
          return self.done(pc, next, State { loc, owned: false });
        }
        let state = State {
          owned: state.owned && !borrows,
          ..state
        };
        self.any_result(pc, state, slot, covers, *kind)
      }
      Op::Push(b) => {
        let to = self.binding(*b);
        let mut state = state;
        // A sequence pushed onto itself is itself as it was.
        if is_binding(state.loc, *b) {
          let from = self.source(state.loc);
          self.free(pc, Code::Copy, 0, self.temp_ref(), from, 0);
          state = FRESH;
        }
        let from = self.source(state.loc);
        let takes = self.takes(next, state);
        self.emit(pc, Code::Push, u8::from(takes), to, from, 0);
        self.done(pc, next, state)
      }
      Op::Append(b) => {
        let to = self.binding(*b);
        let mut state = state;
        // A text put at its own end is itself as it was.
        if is_binding(state.loc, *b) {
          let from = self.source(state.loc);
          self.free(pc, Code::Copy, 0, self.temp_ref(), from, 0);
          state = FRESH;
        }
        let from = self.source(state.loc);
        self.emit(pc, Code::Append, 0, to, from, 0);
        self.done(pc, next, state)
      }
      Op::SetSlot(..) | Op::SetKey(_) => {
        let (b, code) = match op {
          Op::SetSlot(b, _) => (*b, Code::SetSlot),
          Op::SetKey(at) => (at.0, Code::SetKey),
          _ => unreachable!("matched above"),
        };
        let to = self.binding(b);
        let mut state = state;
        // A table put into itself is itself as it was.
        if is_binding(state.loc, b) {
          let from = self.source(state.loc);
          self.free(pc, Code::Copy, 0, self.temp_ref(), from, 0);
          state = FRESH;
        }
        let from = self.source(state.loc);
        let at = match op {
          Op::SetSlot(_, slot) => *slot,
          Op::SetKey(at) => self.operand(pc, &at.1),
          _ => unreachable!("matched above"),
        };
        let takes = self.takes(next, state);
        self.emit(pc, code, u8::from(takes), to, from, at);
        self.done(pc, next, state)
      }
      // Not there: another name, or never set.
      Op::Clear(Binding::Local(i))
        if self.alias(*i).is_some() || self.uses[*i].private && self.uses[*i].reads == 0 =>
      {
        self.done(pc, next, state)
      }
      Op::Clear(b) => {
        let slot = self.binding(*b);
        if is_binding(state.loc, *b) && self.points[next].live {
          self.emit(pc, Code::Move, 0, self.temp_ref(), slot, 0);
          let owned = !matches!(b, Binding::Local(i) if self.uses[*i].plain);
          return self.done(
            pc,
            next,
            State {
              loc: Loc::Temp,
              owned,
            },
          );
        }
        self.emit(pc, Code::Drop, 0, slot, 0, 0);
        self.done(pc, next, state)
      }
      // Nothing reads what it makes.
      Op::SeqMake(_) | Op::TableMake(..) if !self.points[next].live => self.done(pc, next, state),
      Op::SeqMake(operands) | Op::TableMake(_, operands) => {
        // A sequence that is only made to make a text of it.
        let text = match self.ir.get(next).map(|i| &i.op) {
          Some(Op::Leaf(leaf, ..))
            if !self.literal && matches!(op, Op::SeqMake(_)) && !self.points[next].arrives =>
          {
            leaf.convert
          }
          _ => None,
        };
        let text = match text {
          Some(Convert::Format) => Some(0),
          Some(Convert::Join) => Some(1),
          _ => None,
        };
        // The value it replaces, when only the temporary holds it.
        let old = if state.owned {
          self.temp_ref()
        } else {
          NOTHING
        };
        let (slot, covers) = match text {
          Some(_) => self.any_target(next),
          None => self.any_target(pc),
        };
        let to = place(FRAME, slot);
        let list = self.out.lists.len();
        let makes = match op {
          Op::TableMake(shape, _) => shape.raw(),
          _ => SEQUENCE,
        };
        self.out.lists.extend([operands.len() as u32, makes]);
        for operand in operands {
          let from = match operand {
            // `keep_entries`.
            Operand::Bound(Binding::Local(i))
              if self.uses[*i].sets == 1 && self.points[self.uses[*i].set_at as usize].skipped =>
            {
              NOTHING
            }
            Operand::Const(v) => self.new_constant(v.clone()),
            Operand::Bound(b) => self.binding(*b),
          };
          self.out.lists.push(from);
        }
        let places = &self.out.lists[list + 2..];
        let reuse = slot != self.temp && !places.contains(&to);
        let changed = places.iter().filter(|p| **p != NOTHING).count();
        if reuse && changed == 1 && places.len() > 1 {
          // The others stay: only that entry is set.
          let i = places.iter().position(|p| *p != NOTHING).expect("one");
          let from = places[i];
          self.out.lists.truncate(list);
          self.release(pc, state);
          let takes =
            matches!(operands[i], Operand::Bound(Binding::Local(s)) if self.last_read(s, pc));
          self.emit(pc, Code::SetSlot, u8::from(takes), to, from, i as u32);
        } else if let Some(joins) = text {
          self.release(pc, state);
          // Both have run when it can fail, as the second.
          self.pending += u32::from(self.emitting);
          self.emit(next, Code::Text, joins, to, NOTHING, list as u32);
        } else {
          self.emit(pc, Code::Make, u8::from(reuse), to, old, list as u32);
        }
        if !self.emitting {
          self.out.lists.truncate(list);
        }
        let state = State {
          owned: false,
          ..state
        };
        let pc = pc + usize::from(text.is_some());
        self.any_result(pc, state, slot, covers, Kind::Any)
      }
      Op::Count
      | Op::IterLen(_)
      | Op::TakePath(_)
      | Op::Element(..)
      | Op::EntryKey(_)
      | Op::Rebuild(..)
      | Op::Leaf(..) => {
        let b = self.source(state.loc);
        let at = match op {
          Op::Element(i, _) | Op::EntryKey(i) | Op::Rebuild(i, _) => self.binding(*i),
          _ => 0,
        };
        let (slot, covers) = self.any_target(pc);
        let mut x = u8::from(matches!(op, Op::EntryKey(_)));
        let mut expect = |tag| {
          x = tag;
          Code::Expect
        };
        let code = match op {
          Op::Leaf(leaf, ..) if leaf.convert == Some(Convert::Text) => Code::ToText,
          Op::Leaf(leaf, ..) if b & KIND_MASK == FRAME => match leaf.convert {
            Some(Convert::Int) => Code::ToInt,
            Some(Convert::Float) => Code::ToFloat,
            Some(Convert::ExpectInt) => expect(INT),
            Some(Convert::ExpectFloat) => expect(FLOAT),
            Some(Convert::ExpectBool) => expect(BOOL),
            _ => Code::Leaf,
          },
          Op::Leaf(..) => Code::Leaf,
          Op::Count => Code::Count,
          Op::Element(..) | Op::EntryKey(_) => Code::Element,
          _ => Code::Generic,
        };
        let mut state = state;
        if code == Code::Expect && state.owned && state.loc == Loc::Temp {
          // Nothing to release if it is what is expected; if not, the
          // instruction does.
          state.owned = false;
          x |= if slot == self.temp { 0 } else { ENDS };
        }
        if self.lent == pc {
          x |= BORROWED;
        }
        self.emit(pc, code, x, place(FRAME, slot), b, at);
        let kind = match op {
          Op::Count | Op::IterLen(_) => Kind::Int,
          Op::Leaf(_, kind) => *kind,
          _ => Kind::Any,
        };
        self.any_result(pc, state, slot, covers, kind)
      }
      Op::VmCall | Op::CallFlat => self.call_site(pc, state),
    }
  }

  /// Whether nothing reads what `slot` holds once instruction `pc` did,
  /// before it is set again: it, and the slot it may be another name for,
  /// are set in one place and read in one, each time the one after the
  /// other, and no other slot is a name for it.
  fn last_read(&self, slot: usize, pc: usize) -> bool {
    let (mut slot, mut read, mut names) = (slot, pc, 0);
    loop {
      let u = &self.uses[slot];
      let set = u.set_at as usize;
      let once = (u.sets, u.reads, u.read_at as usize) == (1, 1, read);
      if !once || !u.private || u.plain || set == 0 || set >= read {
        return false;
      }
      match u.alias {
        None => {
          let here = Some(Loc::Slot(slot as u32));
          let others = self.uses.iter().filter(|u| u.alias == here).count();
          // Whoever reads came by the setting, and has not read since.
          let one_way = |p: &Point| p.from as usize >= set && !p.again;
          return others == names
            && pc - set <= 256
            && self.points[set + 1..=pc].iter().all(one_way);
        }
        // `from | Set(slot)`, and nothing else reads what `from` left.
        Some(Loc::Slot(from))
          if !self.points[set + 1].live
            && matches!(self.ir[set - 1].op, Op::Get(Binding::Local(s)) if s == from as usize) =>
        {
          (slot, read) = (from as usize, set - 1);
          names += 1;
        }
        Some(_) => return false,
      }
    }
  }

  /// Whether the value is in the temporary alone, with no reader from
  /// `next` on.
  fn takes(&self, next: usize, state: State) -> bool {
    state.owned && state.loc == Loc::Temp && !self.points[next].live
  }

  /// Before the code ends or stops with the value elsewhere.
  fn release_unless(&mut self, pc: usize, state: State) {
    if state.loc != Loc::Temp {
      self.release(pc, state);
    }
  }

  /// The flow ends here with the value.
  fn end(&mut self, pc: usize, state: State) {
    let from = self.source(state.loc);
    self.release_unless(pc, state);
    let Some(body) = self.body else {
      let x = u8::from(from == self.temp_ref());
      self.emit(pc, Code::End, x, 0, from, self.ir.len() as u32);
      return;
    };
    let code = if from & KIND_MASK == FRAME {
      Code::Return
    } else {
      Code::ReturnAny
    };
    let (x, a) = match self.releases {
      _ if !self.emitting
        || self.uses[body.input_slot + 1..self.temp]
          .iter()
          .all(|u| u.plain) =>
      {
        (0, 0)
      }
      Some(list) => (RELEASES, list),
      None => {
        let list = self.out.lists.len();
        self.out.lists.push(0);
        for slot in body.input_slot + 1..self.temp {
          if !self.uses[slot].plain {
            self.out.lists.push(slot as u32);
          }
        }
        self.out.lists[list] = (self.out.lists.len() - list - 1) as u32;
        self.releases = Some(list as u32);
        (RELEASES, list as u32)
      }
    };
    self.emit(pc, code, x, a, from, 0);
  }

  /// The jump just emitted, for the flow's at `pc`, may leave for `t` with
  /// `state`.
  fn branch(&mut self, pc: usize, t: u32, state: State) {
    let ends = t as usize == self.ir.len();
    if !ends {
      self.join(t, state);
    }
    if self.emitting && (ends || self.converts(t, state)) {
      let at = self.out.code.len() - 1;
      self.detours.push((at, pc, state, t));
    }
  }

  /// The next instruction is a conditional jump, the only reader of this
  /// one's result, and nothing else reaches it: when it jumps, and where.
  fn read_by_jump(&self, pc: usize) -> Option<(bool, u32)> {
    if self.literal || self.points[pc + 1].arrives {
      return None;
    }
    let (flag, t) = match self.ir.get(pc + 1)?.op {
      Op::JumpIf(t) => (true, t),
      Op::JumpIfNot(t) => (false, t),
      _ => return None,
    };
    (!self.points[pc + 2].live && !self.points[t as usize].live).then_some((flag, t))
  }

  #[allow(clippy::too_many_arguments)]
  fn fused(&mut self, pc: usize, code: Code, x: u8, a: u32, b: u32, t: u32, state: State) -> usize {
    self.emit(pc, code, x, a, b, t);
    if self.emitting {
      let at = self.costs.last_mut().expect("just pushed");
      at.taken += 1;
    }
    let state = State {
      loc: Loc::Dead,
      ..state
    };
    self.branch(pc, t, state);
    self.done(pc, pc + 2, state)
  }

  fn call_site(&mut self, pc: usize, state: State) -> usize {
    let call = self.call(pc);
    let takes_input = !call.def().ignores_input();
    let (slot, covers) = if self.body.is_some() {
      self.any_target(pc)
    } else {
      (self.temp, 1)
    };
    let output = Kind::of(call.def().output);
    let mut x = if slot == self.temp || self.uses[slot].plain {
      0
    } else {
      OWNS
    };
    let slots = call.args.len() + 1;
    let mut site = Site {
      pc: pc as u32,
      lent: 0,
      owned: 0,
      slots: slots as u32,
    };
    if self.body.is_none() {
      // The engine's frame has no room for arguments: they are read when the
      // call is made. What a slot of the frame or a constant holds is lent,
      // since the frame does not run meanwhile; the mesh's may change.
      let lent = |i: usize, lend: bool| if i < MASKED && lend { 1 << i } else { 0 };
      for (i, argument) in call.args.iter().enumerate() {
        site.lent |= lent(i, !matches!(argument, Operand::Bound(Binding::Mesh(_))));
      }
      if takes_input {
        site.lent |= lent(slots - 1, matches!(state.loc, Loc::Slot(_) | Loc::Const(_)));
      }
      site.owned = !site.lent;
      let input = if takes_input {
        self.source(state.loc)
      } else {
        self.release(pc, state);
        NOTHING
      };
      let to = place(FRAME, slot);
      self.emit(pc, Code::CallOut, x | RELEASES, input, 0, to);
      self.site(pc, site);
      return self.done(pc, pc + 1, FRESH);
    }
    let window = self.temp + 1;
    self.reach = self.reach.max(window + slots);
    for (i, arg) in call.args.iter().enumerate() {
      let from = match arg {
        Operand::Const(v) => self.new_constant(v.clone()),
        Operand::Bound(b) => self.binding(*b),
      };
      let plain = match arg {
        Operand::Const(v) => v.is_plain(),
        Operand::Bound(Binding::Local(s)) => self.uses[*s].plain,
        Operand::Bound(Binding::Mesh(_)) => false,
      };
      let lend = i < MASKED && !matches!(arg, Operand::Bound(Binding::Mesh(_)));
      self.argument(pc, &mut site, window, i, from, plain, lend);
    }
    let input = window + call.args.len();
    if takes_input {
      match state.loc {
        // Computed there.
        Loc::Slot(s) if s as usize == input => {}
        Loc::Temp => {
          let (to, temp) = (place(FRAME, input), self.temp_ref());
          if state.owned {
            self.free(pc, Code::Move, 0, to, temp, 0);
            own(&mut site, call.args.len());
          } else {
            self.free(pc, Code::Copy, 0, to, temp, 0);
          }
        }
        loc => {
          let from = self.source(loc);
          let (plain, lend) = match loc {
            Loc::Slot(s) => (self.uses[s as usize].plain, true),
            Loc::Const(_) => (false, true),
            _ => (false, false),
          };
          let lend = lend && call.args.len() < MASKED;
          self.argument(pc, &mut site, window, call.args.len(), from, plain, lend);
        }
      }
    } else {
      self.release(pc, state);
      let none = self.new_constant(Var::None);
      self.free(pc, Code::Copy, 0, place(FRAME, input), none, 0);
    }
    if site.lent != 0 || site.owned != 0 || slots > MASKED {
      x |= RELEASES;
    }
    let to = place(FRAME, slot);
    self.emit(pc, Code::Call, x, place(FRAME, window), 0, to);
    if self.emitting {
      self.calls.push((self.out.code.len() - 1, pc));
    }
    self.site(pc, site);
    self.any_result(
      pc,
      State {
        owned: false,
        ..state
      },
      slot,
      covers,
      output,
    )
  }

  /// The `Code::Site` after a call.
  fn site(&mut self, pc: usize, site: Site) {
    let index = self.out.sites.len() as u32;
    self.free(pc, Code::Site, 0, index, 0, 0);
    if self.emitting {
      self.out.sites.push(site);
    }
  }

  #[allow(clippy::too_many_arguments)]
  fn argument(
    &mut self,
    pc: usize,
    site: &mut Site,
    window: usize,
    i: usize,
    from: Ref,
    plain: bool,
    lend: bool,
  ) {
    let to = place(FRAME, window + i);
    if plain {
      self.free(pc, Code::Copy, 0, to, from, 0);
    } else if lend {
      self.free(pc, Code::Lend, 0, to, from, 0);
      site.lent |= 1 << i;
    } else {
      self.free(pc, Code::Copy, 0, to, from, 0);
      own(site, i);
    }
  }

  /// Conditional jumps whose value has to move on the way: each goes
  /// through a few instructions of its own at the end.
  fn detour(&mut self) {
    for (jump, pc, state, to) in std::mem::take(&mut self.detours) {
      let here = self.out.code.len() as u32;
      if to as usize == self.ir.len() {
        self.end(pc, state);
      } else {
        self.go(pc, to, state);
        self.free(pc, Code::Jump, 0, 0, 0, to);
      }
      self.out.code[jump].c = here | HERE;
    }
    // From the flow's instructions to the ones here.
    for ins in &mut self.out.code[self.start..] {
      if !jumps(ins.code) {
        continue;
      }
      ins.c = if ins.c & HERE != 0 {
        ins.c & !HERE
      } else {
        self.points[ins.c as usize].label
      };
    }
  }

  /// A jump back to a test that leaves the loop, with the end of the loop
  /// after the jump: the test the other way round, in place of the jump.
  fn rotate(&mut self) {
    if self.literal {
      return;
    }
    for i in self.start..self.out.code.len() {
      let Ins {
        code: Code::Jump,
        c: top,
        ..
      } = self.out.code[i]
      else {
        continue;
      };
      let test = self.out.code[top as usize];
      let counts = test.code == Code::LoopTest && self.counts(top as usize, i);
      let (at, cost) = (
        self.out.at[top as usize],
        self.costs[(top as usize).wrapping_sub(self.start)],
      );
      let Some(code) = reversed(test) else {
        continue;
      };
      if top as usize >= i || test.c as usize != i + 1 {
        continue;
      }
      let before = self.costs[i - self.start].taken;
      self.out.code[i] = Ins {
        code: if counts { Code::LoopBackInt } else { code.0 },
        x: code.1,
        c: top + 1,
        ..test
      };
      self.out.at[i] = at;
      self.costs[i - self.start] = Cost {
        lead: before + cost.lead,
        // The other way round here too.
        through: before + cost.taken,
        taken: before + cost.through,
      };
    }
  }

  /// Whether the counter the `LoopTest` at `top` found to be an Int is one
  /// at the jump back at `from` too, by the flow's own instructions: nothing
  /// between the two writes it, and whatever arrives between them, by a jump
  /// or when the engine goes on, comes from between them as well, so it came
  /// by the test. `verify` looks at the same on the code this becomes.
  fn counts(&self, top: usize, from: usize) -> bool {
    let (test, jump) = (self.out.at[top].pc as usize, self.out.at[from].pc as usize);
    let Op::LoopTest(Binding::Local(counter), _) = self.ir[test].op else {
      return false;
    };
    (test + 1..=jump).all(|pc| {
      let (i, point) = (&self.ir[pc], &self.points[pc]);
      let inside = point.from as usize >= test && point.until as usize <= jump;
      // A leaf may write any slot it knows of.
      (!point.arrives || inside) && !i.mentions_local(counter)
    })
  }

  /// Adding a number to make a call's input goes after the copies of its
  /// other arguments, next to the call (`AddIntICall`). They read and write
  /// other slots, and hold nothing if it fails.
  fn gather_calls(&mut self) {
    if self.literal || self.body.is_none() {
      return;
    }
    let temp = self.temp_ref();
    let plain = |code: &Ins| matches!(code.code, Code::Copy | Code::CopySlot);
    for (call, _) in &self.calls {
      let code = &self.out.code[self.start..*call];
      let copies = code.iter().rev().take_while(|i| plain(i)).count();
      let first = *call - copies;
      // Into the input's own slot: nothing jumps between it and the call
      // (`feeds`).
      let adds = |i: &Ins| matches!(i.code, Code::AddIntI | Code::AddIntIC) && i.a > temp;
      if copies == 0 || !code[..code.len() - copies].last().is_some_and(adds) {
        continue;
      }
      let add = &mut self.out.code[first - 1];
      // The last Int is another by then.
      add.code = Code::AddIntI;
      self.out.code[first - 1..*call].rotate_left(1);
      self.out.at[first - 1..*call].rotate_left(1);
      self.costs[first - 1 - self.start..*call - self.start].rotate_left(1);
    }
  }

  /// What an instruction can do together with the one before it, or after.
  fn join_pairs(&mut self) {
    if self.literal {
      return;
    }
    let code = &mut self.out.code[self.start..];
    for i in 1..code.len() {
      let joined = match (code[i - 1].code, code[i].code) {
        (Code::AddIntI, Code::Call) => Code::AddIntICall,
        // Where every instruction ends in its own jump, two do as well, and
        // a loop of nothing else came out slower with one.
        (Code::AddIntI, Code::LoopBackInt) if !cfg!(direct_dispatch) => Code::AddIntILoop,
        (Code::Inc, Code::LoopBackInt) => Code::IncLoop,
        (code, _) => code,
      };
      code[i - 1].code = joined;
    }
    for i in 0..code.len() {
      if makes_int(code[i].code) {
        code[i].x = then::of(code[i + 1].code);
      }
      if code[i].code != Code::Call {
        continue;
      }
      let Ins {
        x: 0, c: output, ..
      } = code[i]
      else {
        continue;
      };
      // Past the site.
      if matches!(code[i + 2], Ins { code: Code::Return, x: 0, b, .. } if b == output) {
        code[i].x = TAIL;
      }
    }
  }

  /// Prices the jumps. A run holds back, at every instruction, what the
  /// rest of its straight line can cost, so that going straight on is never
  /// looked at; a jump or a call pays the difference between the line it
  /// leaves and the one it joins, and looks once.
  fn price(&mut self) {
    let costs = &self.costs;
    let Program { code, at, .. } = &mut *self.out;
    let (code, at) = (&mut code[self.start..], &mut at[self.start..]);
    let mut tail = 0u16;
    for ((ins, at), cost) in code.iter().zip(at.iter_mut()).zip(costs).rev() {
      tail = match ins.code {
        // The line ends here: what follows a call is looked at when it
        // returns.
        Code::Jump => cost.taken,
        Code::Return | Code::ReturnAny | Code::End | Code::Stop | Code::Call | Code::CallOut => {
          cost.lead
        }
        _ => cost.through + tail,
      };
      (at.lead, at.tail) = (cost.lead, tail);
    }
    for i in 0..code.len() {
      let (ins, cost) = (&mut code[i], costs[i]);
      let owed = match ins.code {
        Code::Call | Code::CallOut => {
          i32::from(cost.through - cost.lead) + i32::from(at[i + 1].tail)
        }
        code if jumps(code) => {
          let to = ins.c - self.start as u32;
          ins.c = ((i64::from(to) - i as i64) * size_of::<Ins>() as i64) as i32 as u32;
          i32::from(at[to as usize].tail) + i32::from(cost.taken) - i32::from(at[i].tail)
        }
        _ => 0,
      };
      ins.fuel = i16::try_from(owed).expect("a straight line is short");
    }
  }
}

/// A jump's target is an instruction here, not one of the flow's.
const HERE: u32 = 1 << 31;

fn own(site: &mut Site, i: usize) {
  if i < MASKED {
    site.owned |= 1 << i;
  }
}

fn is_binding(loc: Loc, b: Binding) -> bool {
  match (loc, b) {
    (Loc::Slot(i), Binding::Local(j)) | (Loc::Mesh(i), Binding::Mesh(j)) => i as usize == j,
    _ => false,
  }
}

/// A constant that is a Float in the pool when used with one
/// (`Translator::number`).
fn counts_as_float(v: &Var) -> bool {
  match v {
    Var::Float(_) => true,
    Var::Int(n) => i32::try_from(*n).is_ok(),
    _ => false,
  }
}

/// Where the number of a Float constant is: after its tag, by the layout
/// `Var` declares (`repr(u8)`).
fn float_at(constant: Ref) -> u32 {
  (constant & !KIND_MASK) + 8
}

/// The instruction for `b op c`, and its `x` and `c`.
fn arithmetic(op: BinOp, kind: Kind, b: Ref, c: Ref, rhs: Option<&Var>) -> (Code, u8, u32) {
  let framed = |r: Ref| r & KIND_MASK == FRAME;
  if op as u8 > BinOp::Divide as u8 {
    return match (op, kind, rhs) {
      (BinOp::Mod, Kind::Int, Some(Var::Int(n @ 1..=0x7fff_ffff))) if framed(b) => {
        (Code::ModIntI, 0, *n as u32)
      }
      _ => (Code::ArithRest, op as u8, c),
    };
  }
  let any = (Code::Arith, op as u8, c);
  let from_int = |v: &Var| u8::from(matches!(v, Var::Int(_)));
  if !framed(b) {
    return any;
  }
  match (kind, rhs) {
    (Kind::Int, Some(Var::Int(n))) => {
      let n = if op == BinOp::Subtract {
        n.checked_neg()
      } else {
        Some(*n)
      };
      match (op, n.and_then(|n| i32::try_from(n).ok())) {
        (BinOp::Add | BinOp::Subtract, Some(n)) => (Code::AddIntI, 0, n as u32),
        (BinOp::Multiply, Some(n)) => (Code::MulIntI, 0, n as u32),
        _ => any,
      }
    }
    (Kind::Float, Some(v)) if counts_as_float(v) => match op {
      BinOp::Add => (Code::AddFloatK, from_int(v), float_at(c)),
      BinOp::Multiply => (Code::MulFloatK, from_int(v), float_at(c)),
      _ => any,
    },
    (Kind::Float4, _) if op == BinOp::Add => (Code::AddFloat4, 0, c),
    (Kind::Int, _) if framed(c) => match op {
      BinOp::Add => (Code::AddInt, 0, c),
      BinOp::Subtract => (Code::SubInt, 0, c),
      BinOp::Multiply => (Code::MulInt, 0, c),
      _ => any,
    },
    (Kind::Float, _) if framed(c) => match op {
      BinOp::Add => (Code::AddFloat, 0, c),
      BinOp::Subtract => (Code::SubFloat, 0, c),
      BinOp::Multiply => (Code::MulFloat, 0, c),
      BinOp::Divide => (Code::DivFloat, 0, c),
      _ => any,
    },
    _ => any,
  }
}

/// The jump on `cmp` of `a` and `b`, and its `x` and `b`.
fn comparison(cmp: Cmp, kind: Kind, a: Ref, b: Ref, rhs: Option<&Var>) -> (Code, u8, u32) {
  let framed = |r: Ref| r & KIND_MASK == FRAME;
  let any = (Code::JumpCompare, cmp as u8, b);
  if !framed(a) {
    return any;
  }
  let pick = |codes: [Code; 4]| codes[cmp as usize];
  match (kind, rhs) {
    (Kind::Int, Some(Var::Int(n))) => match i32::try_from(*n) {
      Ok(n) => (
        pick([
          Code::LessIntI,
          Code::LessEqualIntI,
          Code::MoreIntI,
          Code::MoreEqualIntI,
        ]),
        0,
        n as u32,
      ),
      Err(_) => any,
    },
    (Kind::Float, Some(v)) if counts_as_float(v) => (
      pick([
        Code::LessFloatK,
        Code::LessEqualFloatK,
        Code::MoreFloatK,
        Code::MoreEqualFloatK,
      ]),
      0,
      float_at(b),
    ),
    (Kind::Int, _) if framed(b) => (
      pick([
        Code::LessInt,
        Code::LessEqualInt,
        Code::MoreInt,
        Code::MoreEqualInt,
      ]),
      0,
      b,
    ),
    (Kind::Float, _) if framed(b) => (
      pick([
        Code::LessFloat,
        Code::LessEqualFloat,
        Code::MoreFloat,
        Code::MoreEqualFloat,
      ]),
      0,
      b,
    ),
    _ => any,
  }
}

/// The jump that is taken when `ins` is not, with its `x`; `None` for what
/// has none.
fn reversed(ins: Ins) -> Option<(Code, u8)> {
  let cmp = |x: u8| [Cmp::Less, Cmp::LessEqual, Cmp::More, Cmp::MoreEqual][x as usize];
  let code = match ins.code {
    Code::LessInt => Code::MoreEqualInt,
    Code::LessEqualInt => Code::MoreInt,
    Code::MoreInt => Code::LessEqualInt,
    Code::MoreEqualInt => Code::LessInt,
    Code::LessIntI => Code::MoreEqualIntI,
    Code::LessEqualIntI => Code::MoreIntI,
    Code::MoreIntI => Code::LessEqualIntI,
    Code::MoreEqualIntI => Code::LessIntI,
    Code::EqualIntI => Code::NotEqualIntI,
    Code::NotEqualIntI => Code::EqualIntI,
    Code::LessFloat => Code::MoreEqualFloat,
    Code::LessEqualFloat => Code::MoreFloat,
    Code::MoreFloat => Code::LessEqualFloat,
    Code::MoreEqualFloat => Code::LessFloat,
    Code::LessFloatK => Code::MoreEqualFloatK,
    Code::LessEqualFloatK => Code::MoreFloatK,
    Code::MoreFloatK => Code::LessEqualFloatK,
    Code::MoreEqualFloatK => Code::LessFloatK,
    Code::JumpCompare => return Some((Code::JumpCompare, cmp(ins.x).negated() as u8)),
    Code::JumpEqual => return Some((Code::JumpEqual, ins.x ^ 1)),
    Code::JumpTrue => Code::JumpFalse,
    Code::JumpFalse => Code::JumpTrue,
    Code::LoopTest => Code::LoopBack,
    _ => return None,
  };
  Some((code, 0))
}
