//! What the loop takes on trust about register code, checked: every place an
//! instruction names is one of its frame, of the mesh or of the constants,
//! as its kind says; every jump lands in the same body; and no body runs on
//! past its end. Runs over all code the translator makes wherever outputs
//! are checked too (`shards::leaf::OUTPUT_CHECKS`: debug builds, Miri).

use super::BORROWED;
use super::code::{
  CONST, Code, FRAME, Ins, KIND_MASK, MESH, NOTHING, Program, RELEASES, Ref, TAIL, chain, jumps,
  makes_int, plain, then,
};
use crate::inline::Instruction;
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
  match plain(code) {
    AddInt | SubInt | MulInt | AddFloat | SubFloat | MulFloat | DivFloat => [Frame, Frame, Frame],
    AddIntI | MulIntI | ModIntI | ToInt | ToFloat | Expect | CopySlot => [Frame, Frame, Other],
    AddFloatK | MulFloatK => [Frame, Frame, Float],
    AddFloat4 => [Frame, Frame, Read],
    Arith | ArithRest | Compare | Equal | Take | TakeLent | Element => [Frame, Read, Read],
    Copy | Lend | TakeSlot | TakeSlotLent | Leaf | Generic | ToText | Count => [Frame, Read, Other],
    Assign | SetSlot | Push | Append => [Change, Read, Other],
    Move => [Change, Change, Other],
    SetKey => [Change, Read, Read],
    Drop | LoopTest | LoopBack | LoopBackInt => [Frame, Other, Other],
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
    AddIntICall | AddIntILoop | IncLoop | AddIntC | AddIntIC | SubIntC | MulIntC | MulIntIC
    | ModIntIC | LessIntIC | LessEqualIntIC | MoreIntIC | MoreEqualIntIC | EqualIntIC
    | NotEqualIntIC => {
      unreachable!("not as they are (`plain`)")
    }
  }
}

/// How much there is of what a body's code may name.
pub(crate) struct Bounds<'a> {
  /// Slots of its frame, or that it may use of the flat stack.
  pub frame: usize,
  pub mesh: usize,
  /// Every instruction of the program a run may start at.
  pub starts: &'a [usize],
  /// The flow's, by `At::pc`.
  pub ir: &'a [Instruction],
}

/// Checks the code from `start` on, one body's.
pub(crate) fn verify(program: &Program, start: usize, bounds: &Bounds<'_>) {
  let code = &program.code[start..];
  counters(program, start, bounds);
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
    if chain(ins.code).is_some() {
      let before = i.checked_sub(1).map(|i| &code[i]);
      let reads = if jumps(ins.code) { ins.a } else { ins.b };
      assert!(
        before.is_some_and(|b| makes_int(b.code) && b.a == reads),
        "{i}: {ins:?} has no Int from {before:?}"
      );
    }
    if ins.x & BORROWED != 0 && matches!(ins.code, Code::ToInt | Code::ToFloat | Code::Count) {
      frame(ins.b);
    }
    if matches!(ins.code, Code::SetSlot | Code::SetKey | Code::Push) && ins.x != 0 {
      // Taken.
      place(ins.b, false);
    }
    if makes_int(ins.code) && ins.x != then::OTHER {
      let next = code.get(i + 1).map(|next| next.code);
      assert!(
        next.map(then::of) == Some(ins.x),
        "{i}: {ins:?} before {next:?}"
      );
    }
    let joined = match ins.code {
      Code::AddIntICall => Some(Code::Call),
      Code::AddIntILoop | Code::IncLoop => Some(Code::LoopBackInt),
      _ => None,
    };
    if joined.is_some() {
      let next = code.get(i + 1).map(|next| next.code);
      assert!(next == joined, "{i}: {ins:?} before {next:?}");
    }
    if ins.code == Code::Call && ins.x & TAIL != 0 {
      let next = &code[i + 2];
      assert!(
        ins.x == TAIL && next.code == Code::Return && next.x == 0 && next.b == ins.c,
        "{i}: {ins:?} before {next:?}"
      );
    }
    if jumps(ins.code) {
      let to = i as i64 + i64::from(ins.c as i32) / size_of::<Ins>() as i64;
      let lands = usize::try_from(to).is_ok_and(|to| to < code.len());
      assert!(lands, "{i}: {ins:?} jumps to {to} of {}", code.len());
      let chained = chain(code[to as usize].code).is_some();
      assert!(!chained, "{i}: {ins:?} jumps between two that go together");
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

/// Every `LoopBackInt` finds an Int in its counter's slot, which it reads
/// without a look. Not by where the loop is, as the translator sees it
/// (`Translator::counts`), but by every way to it: going back from it along
/// the code, each comes to an instruction that looked at the slot and found
/// one, and before that to no start of a run, nor to anything else that has
/// to do with the slot.
fn counters(program: &Program, start: usize, bounds: &Bounds<'_>) {
  let code = &program.code[start..];
  if !code.iter().any(|ins| ins.code == Code::LoopBackInt) {
    return;
  }
  let target =
    |i: usize| (i as i64 + i64::from(code[i].c as i32) / size_of::<Ins>() as i64) as usize;
  let mut before: Vec<Vec<usize>> = vec![Vec::new(); code.len()];
  for (i, ins) in code.iter().enumerate() {
    if jumps(ins.code) {
      before[target(i)].push(i);
    }
    match ins.code {
      Code::Jump | Code::Return | Code::ReturnAny | Code::End | Code::Stop | Code::Site => {}
      Code::Call | Code::CallOut => before[i + 2].push(i),
      _ => before[i + 1].push(i),
    }
  }
  let mut seen = vec![usize::MAX; code.len()];
  for (at, ins) in code.iter().enumerate() {
    if ins.code != Code::LoopBackInt {
      continue;
    }
    let counter = ins.a;
    let mut next = vec![at];
    seen[at] = at;
    while let Some(i) = next.pop() {
      assert!(
        !bounds.starts.contains(&(start + i)),
        "{at}: {ins:?}: a run that starts at {i} gets there without a look at its counter"
      );
      for &from in &before[i] {
        let by = &code[from];
        // It found an Int there, and left one, or did not go on. Of the
        // unchecked one that is what this shows, for each time it runs from
        // the times before.
        let looked = matches!(by.code, Code::LoopTest | Code::LoopBack | Code::LoopBackInt);
        if looked && by.a == counter || std::mem::replace(&mut seen[from], at) == at {
          continue;
        }
        let names = fields(plain(by.code)).into_iter().zip([by.a, by.b, by.c]);
        let slot = |field| !matches!(field, Field::Float | Field::List | Field::Other);
        let named = names
          .into_iter()
          .any(|(field, r)| slot(field) && r == counter);
        let leaf = matches!(
          by.code,
          Code::Leaf | Code::ToInt | Code::ToFloat | Code::ToText
        ) || by.code == Code::Expect;
        let binds = leaf && bounds.ir[program.at[start + from].pc as usize].may_mention_any();
        assert!(!named && !binds, "{at}: {ins:?} after {from}: {by:?}");
        next.push(from);
      }
    }
  }
}
