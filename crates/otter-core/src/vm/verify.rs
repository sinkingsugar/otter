//! What the loop takes on trust about register code, checked: every place an
//! instruction names is one of its frame, of the mesh or of the constants,
//! as its kind says; every jump lands in the same body; and no body runs on
//! past its end. Runs over all code the translator makes wherever outputs
//! are checked too (`shards::leaf::OUTPUT_CHECKS`: debug builds, Miri).

use super::BORROWED;
use super::code::{
  CONST, Code, FRAME, Ins, KIND_MASK, MESH, NOTHING, Program, RELEASES, Ref, jumps,
};
use crate::var::Var;

/// What a field of an instruction is.
#[derive(Clone, Copy, PartialEq)]
enum Field {
  /// A slot of the frame, used without a look at its kind.
  Frame,
  /// One that is read, of any kind.
  Read,
  /// One that is changed: any but a constant.
  Change,
  /// The same as `Read`, or nothing.
  Maybe,
  /// The number of a Float constant, by its byte.
  Float,
  /// A constructor's list.
  List,
  /// A number, or checked by itself.
  Other,
}

fn fields(code: Code) -> [Field; 3] {
  use Code::*;
  use Field::*;
  match code {
    AddInt | SubInt | MulInt | AddFloat | SubFloat | MulFloat | DivFloat => [Frame, Frame, Frame],
    AddIntI | MulIntI | ModIntI | ToInt | ToFloat | Expect => [Frame, Frame, Other],
    AddFloatK | MulFloatK => [Frame, Frame, Float],
    AddFloat4 => [Frame, Frame, Read],
    Arith | ArithRest | Compare | Equal | Take | TakeLent => [Frame, Read, Read],
    Copy | Lend | TakeSlot | TakeSlotLent | Leaf | Generic => [Frame, Read, Other],
    Assign | SetSlot | Push => [Change, Read, Other],
    Move => [Change, Change, Other],
    SetKey => [Change, Read, Read],
    Drop | LoopTest | LoopBack => [Frame, Other, Other],
    Inc => [Change, Other, Other],
    LessInt | LessEqualInt | MoreInt | MoreEqualInt | LessFloat | LessEqualFloat | MoreFloat
    | MoreEqualFloat => [Frame, Frame, Other],
    LessIntI | LessEqualIntI | MoreIntI | MoreEqualIntI | EqualIntI | NotEqualIntI => {
      [Frame, Other, Other]
    }
    LessFloatK | LessEqualFloatK | MoreFloatK | MoreEqualFloatK => [Frame, Float, Other],
    JumpCompare | JumpEqual | Assert => [Read, Read, Other],
    JumpTrue | JumpFalse => [Read, Other, Other],
    Make => [Frame, Maybe, List],
    Text => [Frame, Other, List],
    Call => [Frame, Other, Frame],
    CallOut => [Maybe, Other, Frame],
    Return => [Other, Frame, Other],
    ReturnAny | End | Stop => [Other, Read, Other],
    Nop | Jump | Site | Body => [Other, Other, Other],
  }
}

/// How much there is of what a body's code may name.
pub(crate) struct Bounds {
  /// Slots of its frame, or that it may use of the flat stack.
  pub frame: usize,
  pub mesh: usize,
}

/// Checks the code from `start` on, one body's.
pub(crate) fn verify(program: &Program, start: usize, bounds: &Bounds) {
  let code = &program.code[start..];
  for (i, ins) in code.iter().enumerate() {
    let place = |r: Ref, constants: bool| {
      let (kind, offset) = (r & KIND_MASK, (r & !KIND_MASK) as usize);
      let end = match kind {
        FRAME => bounds.frame,
        MESH => bounds.mesh,
        CONST if constants => program.consts.len(),
        _ => 0,
      };
      let inside = offset.is_multiple_of(size_of::<Var>()) && offset / size_of::<Var>() < end;
      assert!(inside, "{i}: {ins:?} names {r} of {end}");
    };
    let frame = |r: Ref| {
      assert!(r & KIND_MASK == FRAME, "{i}: {ins:?} wants a slot, not {r}");
      place(r, false);
    };
    for (field, r) in fields(ins.code).into_iter().zip([ins.a, ins.b, ins.c]) {
      match field {
        Field::Frame => frame(r),
        Field::Read => place(r, true),
        Field::Change => place(r, false),
        Field::Maybe if r == NOTHING => {}
        Field::Maybe => place(r, true),
        Field::Float => {
          let float = program.consts.get(r as usize / size_of::<Var>());
          let float = matches!(float, Some(Var::Float(_))) && r as usize % size_of::<Var>() == 8;
          assert!(float, "{i}: {ins:?} names no Float constant");
        }
        Field::List => {
          let list = &program.lists[r as usize..];
          for r in &list[2..][..list[0] as usize] {
            if *r != NOTHING {
              place(*r, true);
            }
          }
        }
        Field::Other => {}
      }
    }
    if ins.x & BORROWED != 0 && matches!(ins.code, Code::JumpEqual | Code::Assert) {
      frame(ins.a);
    }
    if matches!(ins.code, Code::Return | Code::ReturnAny) && ins.x & RELEASES != 0 {
      let list = &program.lists[ins.a as usize..];
      let slots = &list[1..][..list[0] as usize];
      assert!(slots.iter().all(|s| (*s as usize) < bounds.frame), "{i}");
    }
    if jumps(ins.code) {
      let to = i as i64 + i64::from(ins.c as i32) / size_of::<Ins>() as i64;
      let lands = usize::try_from(to).is_ok_and(|to| to < code.len());
      assert!(lands, "{i}: {ins:?} jumps to {to} of {}", code.len());
    }
    match ins.code {
      Code::Jump | Code::Return | Code::ReturnAny | Code::End | Code::Stop => {}
      // It comes back after its site.
      Code::Call | Code::CallOut => {
        let site = code.get(i + 1).filter(|s| s.code == Code::Site);
        let site = site.unwrap_or_else(|| panic!("{i}: a call without a site"));
        assert!((site.a as usize) < program.sites.len());
        assert!(i + 2 < code.len(), "{i}: a call at the end");
        if ins.code == Code::Call {
          let first = ins.a as usize / size_of::<Var>();
          let slots = program.sites[site.a as usize].slots as usize;
          assert!(
            first + slots <= bounds.frame,
            "{i}: arguments past {}",
            bounds.frame
          );
        }
      }
      _ => assert!(i + 1 < code.len(), "{i}: {ins:?} runs on past the end"),
    }
  }
}
