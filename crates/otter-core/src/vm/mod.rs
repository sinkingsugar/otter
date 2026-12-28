//! The interpreter: one loop (`execute`) runs every flow's register code
//! (`code`), on a frame of the engine or, for calls, on the flat stack
//! (`stack`), with a fuel limit or without one.
//!
//! A run starts where the engine is in a flow and ends at the flow's end or
//! at the first instruction only the engine can do. A call the flat stack
//! can take whole goes on in the same loop: a call pushes where to return
//! to and changes the code and the base address, a return changes them
//! back. The native stack does not grow with the depth of calls.
//!
//! **Memory.** What the unsafe code here relies on; its comments name these.
//!
//! - *Running*: `Vm::program`, `pc` and `base` go together: an instruction
//!   of that program, and a frame with the slots its body addresses. `run`
//!   sets them from one flow; only a call and a return change them, all at
//!   once, and a call first compares what its callee addresses with the end
//!   of the stack. The programs outlive the run: the flow owns one, the
//!   mesh's image the other, and nothing is added to it while calls run.
//! - *Places*: whatever an instruction names is inside its frame, the mesh
//!   or the constants, and a constant is never written to. The translator
//!   sees to it, and `verify` checks all code it makes in every build that
//!   checks outputs.
//! - *Sole*: nothing else reaches the slots meanwhile. The frame and the mesh
//!   are borrowed for the run, the stack is the run's own. No reference into
//!   a slot outlives the operation that made it, and where one value may be
//!   part of another that is written over, both go as pointers.
//! - *Loans*: a slot can hold the bits of a value another slot owns. It is
//!   not released but overwritten with none, by its reader (`BORROWED`), at
//!   the end of the call it was lent to (`Site::lent`), or by a failure
//!   (`Vm::fail`, `Stack::unwind`).
//!
//! The hot instructions test the tags of what they read; anything unexpected
//! goes to `slow`, which does the same instruction in full. So a wrong type
//! from compose is slower, never a misread value.
//!
//! **Fuel.** For a run without a limit the loop is compiled without any of
//! this (`METERED`). With one, `rest` is what is left of the fuel once the
//! rest of the straight line is paid for (`At::tail`), so only a jump taken, a call and
//! a return look at it. Below zero, `refuel` decides: a look at the clock
//! and a new portion, or, near the end of the budget, the same loop with
//! `CAREFUL`, which looks before every instruction and stops at exactly the
//! unit the budget ends at.

pub(crate) mod code;
pub(crate) mod stack;
#[cfg(any(debug_assertions, feature = "output-checks"))]
mod verify;

use crate::compose_time::Meter;
use crate::error::{Error, Result};
use crate::flow::CompiledFlow;
use crate::inline::{self, Cmp, Frames, Instruction, LeafFrames, Op};
use crate::shards::math::{self, BinOp};
use crate::shards::{data, iterate, values};
use crate::stackless::EngineCalls;
use crate::types::Shape;
use crate::var::{Float4, Table, Var, assign, assign_copy_owning, copy, seq_mut};

use code::{
  At, BORROWED, Code, ENDS, FRAME, Framed, Ins, KIND_MASK, LENDS, NOTHING, OWNS, Program, RELEASES,
  Ref, SEQUENCE, Site,
};
use stack::{Activation, Stack};

/// One run. What the loop keeps in registers (the instruction, `base`,
/// `rest`) is here only between two calls of `execute`.
struct Vm<'a> {
  /// The running code: the flow's on the engine's frame, or the mesh's
  /// image; and its constants.
  program: *const Program,
  consts: *const Var,
  /// The flow's, and its frame's slots.
  framed: *const Framed,
  frame: *mut Var,
  mesh: *mut Var,
  mesh_len: usize,
  /// The next free activation.
  sp: *mut Activation,
  /// Set by the first call to run on the flat stack.
  room: Room,
  pc: *const Ins,
  base: *mut Var,
  rest: i64,
  /// What the meter counts when `rest` and the line's tail are used up.
  portion: i64,
  meter: Option<&'a Meter>,
  /// The meter of a compose-time evaluation: it also counts what is made,
  /// compared and printed by size (`Meter::allocate`, `traverse`, `nest`).
  sized: bool,
  engine: Option<&'a EngineCalls>,
  stack: Option<Box<Stack>>,
  /// The flow's instruction the engine has to do, when a call stopped the
  /// run.
  stopped: Option<usize>,
  error: Option<Error>,
  /// The meter holds what was spent up to the error.
  counted: bool,
  output: Var,
}

/// What a run may use of the flat stack.
#[derive(Clone, Copy)]
struct Room {
  /// The end of the activations, and of the slots.
  sp_end: *mut Activation,
  end: *mut Var,
  /// How many slots the outermost call addresses.
  reach: usize,
}

enum Exit {
  /// The code ended, or stopped for the engine, before this instruction of
  /// the flow: its value is `Vm::output`.
  Done(usize),
  /// `Vm::error`.
  Failed,
  /// `rest` is below zero.
  Fuel,
}

/// What `slow` returns: where to go on (null: `Vm::error` or
/// `Vm::stopped`), and what is left of the fuel. The base is `Vm::base`.
struct Step {
  pc: *const Ins,
  rest: i64,
}

const FAILED: Step = Step {
  pc: std::ptr::null(),
  rest: 0,
};

/// Runs `flow` on `locals` from its instruction `from`, with `input`, until
/// its end or an instruction the engine has to do; returns that and the
/// value. The locals' last slot is the code's own, and left with nothing to
/// release.
pub(crate) fn run(
  flow: &CompiledFlow,
  from: usize,
  input: Var,
  locals: &mut [Var],
  mesh: &mut [Var],
  meter: Option<&Meter>,
  engine: Option<&EngineCalls>,
) -> Result<(usize, Var)> {
  let framed = flow.program(locals.len());
  let program = &framed.program;
  assert!(
    framed.frame == locals.len() && framed.mesh <= mesh.len(),
    "inline binding outside its frame"
  );
  let base = locals.as_mut_ptr();
  let at = framed.entry(from);
  assert!(at < program.code.len(), "a run starts in the code");
  // Nothing in it is dropped with it: a run gives back its stack, its error
  // and its value itself, and most have none of the first two.
  let mut vm = std::mem::ManuallyDrop::new(Vm {
    program,
    consts: program.consts.as_ptr(),
    framed,
    frame: base,
    mesh: mesh.as_mut_ptr(),
    mesh_len: mesh.len(),
    sp: std::ptr::null_mut(),
    room: Room {
      sp_end: std::ptr::null_mut(),
      end: std::ptr::null_mut(),
      reach: 0,
    },
    // Of the whole code: a loop goes back to before where the run starts.
    // SAFETY: checked above.
    pc: unsafe { program.code.as_ptr().add(at) },
    base,
    rest: 0,
    portion: 0,
    meter,
    sized: meter.is_some_and(|m| !m.at_run_time()),
    engine,
    stack: None,
    stopped: None,
    error: None,
    counted: false,
    output: Var::None,
  });
  // SAFETY: the temporary is the frame's last slot. It may still hold what
  // a run that failed left.
  unsafe { assign(&mut *base.add(framed.frame - 1), input) };
  // SAFETY: the frame, the mesh and the code were checked against each
  // other above, and are borrowed for the run.
  unsafe {
    let exit = match meter {
      None => execute::<false, false>(&mut vm),
      Some(meter) => vm.limited(meter),
    };
    match exit {
      Exit::Done(pc) if vm.stack.is_none() => {
        Ok((pc, std::mem::replace(&mut vm.output, Var::None)))
      }
      exit => vm.finish(exit),
    }
  }
}

impl Vm<'_> {
  /// What the instruction at `pc` stands for.
  unsafe fn at(&self) -> &At {
    // SAFETY: `pc` is in the running code, and `at` runs parallel to it.
    unsafe {
      let program = &*self.program;
      &program.at[self.pc.offset_from(program.code.as_ptr()) as usize]
    }
  }

  /// Whose code it is.
  unsafe fn home(&self) -> code::Home {
    // SAFETY: as `at`.
    unsafe { (&*self.program).home(self.at()) }
  }

  /// Fuel the meter has counted before the instruction at `pc`.
  unsafe fn used(&self) -> i64 {
    // SAFETY: Running.
    self.portion - (self.rest + i64::from(unsafe { self.at() }.tail))
  }

  /// Tells the meter what was spent, `units` of this instruction's included.
  unsafe fn pay(&self, units: u16) {
    if let Some(meter) = self.meter {
      // SAFETY: the caller's.
      meter.spent((unsafe { self.used() } + i64::from(units)) as u64);
    }
  }

  /// Runs with a limit, a portion of the fuel at a time.
  #[inline(never)]
  unsafe fn limited(&mut self, meter: &Meter) -> Exit {
    // SAFETY: Running, which the caller has.
    unsafe {
      let (used, stop) = meter.portion();
      self.portion = stop as i64;
      self.rest = stop as i64 - used as i64 - i64::from(self.at().tail);
      let mut careful = false;
      let mut exit = if self.rest < 0 {
        Exit::Fuel
      } else {
        execute::<true, false>(self)
      };
      while let Exit::Fuel = exit {
        self.refuel(&mut careful);
        exit = match careful {
          _ if self.error.is_some() => Exit::Failed,
          false => execute::<true, false>(self),
          true => execute::<true, true>(self),
        };
      }
      if let Exit::Done(_) = exit {
        // The engine pays for what it does itself.
        self.pay(self.at().lead - u16::from(self.stopped.is_some()));
      }
      exit
    }
  }

  /// Ends a run that made calls, or failed.
  #[inline(never)]
  unsafe fn finish(&mut self, exit: Exit) -> Result<(usize, Var)> {
    let result = match exit {
      Exit::Done(pc) => {
        // No call is in progress: what an instance waits with is on the
        // engine's frames alone (docs/runtime-recovery.md §4).
        let first = self.stack.as_ref().map(|stack| stack.first());
        assert!(
          first.is_none_or(|first| first == self.sp),
          "a run ended inside a call"
        );
        Ok((pc, std::mem::replace(&mut self.output, Var::None)))
      }
      // SAFETY: the caller's.
      _ => Err(unsafe { self.fail() }),
    };
    if let Some(stack) = self.stack.take() {
      let engine = self.engine.expect("made the calls");
      engine.flat().put_stack(stack);
    }
    result
  }

  /// `rest` is below zero before the instruction at `pc`.
  #[cold]
  #[inline(never)]
  unsafe fn refuel(&mut self, careful: &mut bool) {
    // SAFETY: Running.
    unsafe {
      let meter = self.meter.expect("a run with a limit");
      let used = self.used();
      let tail = i64::from(self.at().tail);
      let more = if meter.is_last(self.portion as u64) {
        Ok(self.portion as u64)
      } else {
        meter.next_portion(used as u64, tail as u64)
      };
      match more {
        Ok(stop) => {
          self.portion = stop as i64;
          self.rest = self.portion - used - tail;
          *careful = self.rest < 0;
        }
        Err(err) => (self.error, self.counted) = (Some(err), true),
      }
    }
  }

  /// The error, with the meter at what failed and nothing left behind.
  #[cold]
  unsafe fn fail(&mut self) -> Error {
    // SAFETY: Running; what the instruction read is still in its place, and a
    // loan there is one (Loans).
    unsafe {
      let framed = &*self.framed;
      let in_a_call = !std::ptr::eq(self.program, &framed.program);
      if let Some(meter) = self.meter {
        if !self.counted {
          self.pay(self.at().lead);
        }
        if !in_a_call {
          // A run that locates its failure makes no calls here.
          meter.at(self.at().pc as usize);
        }
      }
      // What it was reading may only be lent.
      let ins = &*self.pc;
      let reads = match ins.code {
        Code::TakeLent | Code::TakeSlotLent => Some(ins.b),
        Code::Assert | Code::JumpEqual | Code::EqualIntI | Code::NotEqualIntI => Some(ins.a),
        _ => None,
      };
      if let Some(from) = reads.filter(|_| ins.x & BORROWED != 0) {
        std::ptr::write(self.place(self.base, from), Var::None);
      }
      if in_a_call {
        self.unwind();
      }
      let temp = self.frame.add(framed.frame - 1);
      assign(&mut *temp, Var::None);
      self.error.take().expect("a failure sets the error")
    }
  }

  /// Ends the calls on the flat stack.
  unsafe fn unwind(&mut self) {
    // SAFETY: Running, inside a call: `sp` has at least the outermost
    // activation, whose call wrote `room`. Loans.
    unsafe {
      let mut stack = self.stack.take().expect("a call's");
      // The running body addresses what its header says.
      let call = (*self.sp.sub(1)).pc;
      let reach = if (*call).code == Code::Call {
        let entry = call.byte_offset((*call).b as i32 as isize);
        (*entry.sub(1)).a as usize / size_of::<Var>()
      } else {
        self.room.reach
      };
      // A call's arguments may be in place already, some of them lent.
      let ins = &*self.pc;
      let pending = (ins.code == Code::Call).then(|| {
        let arguments = self.base.byte_add(ins.a as usize);
        (arguments, site(self.program, self.pc))
      });
      let site_of = |pc: *const Ins| {
        // The outermost call is the framed code's own.
        let framed = (*pc).code == Code::CallOut;
        let program = if framed {
          &raw const (*self.framed).program
        } else {
          self.program
        };
        site(program, pc)
      };
      stack.unwind(self.sp, self.base, reach, pending, site_of);
      self.stack = Some(stack);
    }
  }

  /// The address of a place, in a frame at `base`.
  #[inline(always)]
  unsafe fn place(&self, base: *mut Var, r: Ref) -> *mut Var {
    // SAFETY: a place was checked against its frame when the code was made.
    unsafe {
      let from = match r & KIND_MASK {
        FRAME => base,
        code::MESH => self.mesh,
        _ => self.consts.cast_mut(),
      };
      from.byte_add((r & !KIND_MASK) as usize)
    }
  }

  /// The place of the running frame's temporary.
  unsafe fn temp(&self) -> Ref {
    // SAFETY: the running instruction's.
    let frame = unsafe { self.home() }.frame as usize;
    ((frame - 1) * size_of::<Var>()) as Ref
  }

  unsafe fn frames(&self, base: *mut Var) -> Frames {
    Frames {
      locals: base,
      // SAFETY: as `temp`.
      locals_len: unsafe { self.home() }.frame as usize,
      mesh: self.mesh,
      mesh_len: self.mesh_len,
    }
  }
}

/// The site of the call at `pc` of `program`: the instruction after it
/// names it.
unsafe fn site<'a>(program: *const Program, pc: *const Ins) -> &'a Site {
  // SAFETY: the program is alive for the run.
  unsafe { &(&*program).sites[(*pc.add(1)).a as usize] }
}

/// Whether one `match` tells all instructions apart (`build.rs`), or a small
/// one the commonest and a second the rest (`code::FIRST`).
const DIRECT: bool = cfg!(direct_dispatch);

/// Runs until the code ends, fails, or runs out of its portion of fuel.
///
/// # Safety
/// `vm` holds a body, an instruction of it, and a base with the slots its
/// program addresses.
#[inline(never)]
unsafe fn execute<const METERED: bool, const CAREFUL: bool>(vm: &mut Vm<'_>) -> Exit {
  let (mut pc, mut base) = (vm.pc, vm.base);
  // Kept in `vm` too, for what reads it there.
  let mut sp = vm.sp;
  // A constant without a meter.
  let mut rest = if METERED { vm.rest } else { 0 };
  // SAFETY: throughout, places are inside their frames (`Vm::place`). A
  // write over a plain value drops nothing; the instructions that may find
  // another kind there release it.
  unsafe {
    macro_rules! leave {
      ($exit:expr) => {{
        (vm.pc, vm.base) = (pc, base);
        if METERED {
          vm.rest = rest;
        }
        return $exit;
      }};
    }
    // Without a meter none of this is there: not the count, not the look.
    macro_rules! spend {
      ($units:expr) => {
        if METERED {
          rest -= $units;
          if !CAREFUL && rest < 0 {
            leave!(Exit::Fuel);
          }
        }
      };
    }
    #[cfg(any(debug_assertions, feature = "output-checks"))]
    let mut last: *const Ins = std::ptr::null();
    'run: loop {
      #[cfg(any(debug_assertions, feature = "output-checks"))]
      {
        if !last.is_null() && pc == last.add(1) {
          (vm.pc, vm.base, vm.rest) = (last, base, rest);
          if let Err(err) = check(vm, &*last) {
            vm.error = Some(err);
            return Exit::Failed;
          }
        }
        last = pc;
      }
      let ins = &*pc;
      if CAREFUL {
        (vm.pc, vm.base, vm.rest) = (pc, base, rest);
        if !affordable(vm) {
          return Exit::Failed;
        }
      }
      'slow: {
        // A place in the frame.
        macro_rules! slot {
          ($r:expr) => {
            base.cast::<u8>().add($r as usize).cast::<Var>()
          };
        }
        // Any place.
        macro_rules! place {
          ($r:expr) => {{
            let r: Ref = $r;
            let from = match r & KIND_MASK {
              FRAME => base,
              code::MESH => vm.mesh,
              _ => vm.consts.cast_mut(),
            };
            from.byte_add((r & !KIND_MASK) as usize)
          }};
        }
        // A Float of the constants, whatever `Var` it is in.
        macro_rules! constant {
          ($at:expr) => {
            *vm.consts.byte_add($at as usize).cast::<f64>()
          };
        }
        macro_rules! next {
          () => {{
            pc = pc.add(1);
            continue 'run;
          }};
        }
        macro_rules! jump {
          () => {{
            pc = pc.byte_offset(ins.c as i32 as isize);
            spend!(i64::from(ins.fuel));
            continue 'run;
          }};
        }
        macro_rules! int {
          ($op:ident, $rhs:expr) => {{
            let (Var::Int(x), Some(y)) = (&*slot!(ins.b), $rhs) else {
              break 'slow;
            };
            let Some(z) = x.$op(y) else { break 'slow };
            std::ptr::write(slot!(ins.a), Var::Int(z));
            next!()
          }};
        }
        macro_rules! as_float {
          ($r:expr) => {
            match &*slot!($r) {
              Var::Float(n) => Some(*n),
              _ => None,
            }
          };
        }
        macro_rules! float {
        ($op:tt, $rhs:expr) => {{
          let (Some(x), Some(y)) = (as_float!(ins.b), $rhs) else {
            if mixed_into(vm, ins, base) {
              next!()
            }
            break 'slow;
          };
          std::ptr::write(slot!(ins.a), Var::Float(x $op y));
          next!()
        }};
      }
        macro_rules! as_int {
          ($r:expr) => {
            match &*slot!($r) {
              Var::Int(n) => Some(*n),
              _ => None,
            }
          };
        }
        macro_rules! when_int {
        ($op:tt, $rhs:expr) => {{
          let (Var::Int(x), Some(y)) = (&*slot!(ins.a), $rhs) else {
            break 'slow;
          };
          if *x $op y { jump!() } else { next!() }
        }};
      }
        macro_rules! when_float {
        ($op:tt, $rhs:expr) => {{
          // Two Floats: an Int is compared exactly, by `slow`.
          let (Var::Float(x), Some(y)) = (&*slot!(ins.a), $rhs) else {
            break 'slow;
          };
          if *x $op y {
            jump!()
          }
          if x.partial_cmp(&y).is_none() {
            break 'slow;
          }
          next!()
        }};
      }
        macro_rules! returns {
          ($from:expr) => {{
            let from = $from;
            let caller = &*sp.sub(1);
            let call = &*caller.pc;
            if ins.x | call.x != 0 || !copy_plain(caller.base.byte_add(call.c as usize), from) {
              break 'slow;
            }
            let owed = call.fuel;
            // Past the call and its site.
            pc = caller.pc.add(2);
            base = caller.base;
            sp = sp.sub(1);
            vm.sp = sp;
            spend!(i64::from(owed));
            continue 'run;
          }};
        }
        let first = if DIRECT {
          ins.code
        } else {
          let first = code::FIRST[ins.code as usize];
          // SAFETY: so is every entry, which its definition asserts.
          std::hint::assert_unchecked(first as u8 <= code::OTHER as u8);
          first
        };
        match first {
          Code::AddInt => int!(checked_add, as_int!(ins.c)),
          Code::AddIntI => int!(checked_add, Some(i64::from(ins.c as i32))),
          Code::LessIntI => when_int!(<, Some(i64::from(ins.b as i32))),
          Code::LessEqualIntI => when_int!(<=, Some(i64::from(ins.b as i32))),
          Code::MoreIntI => when_int!(>, Some(i64::from(ins.b as i32))),
          Code::MoreEqualIntI => when_int!(>=, Some(i64::from(ins.b as i32))),
          Code::EqualIntI => when_int!(==, Some(i64::from(ins.b as i32))),
          Code::NotEqualIntI => when_int!(!=, Some(i64::from(ins.b as i32))),
          Code::LoopBack => {
            let Var::Int(n) = &mut *slot!(ins.a) else {
              break 'slow;
            };
            if *n > 0 {
              *n -= 1;
              jump!()
            }
            next!()
          }
          Code::Copy => {
            let (to, from) = (slot!(ins.a), place!(ins.b));
            if !copy_plain(to, from) {
              copy_into(to, from);
            }
            next!()
          }
          Code::Inc => {
            let Var::Int(n) = &mut *place!(ins.a) else {
              break 'slow;
            };
            let Some(m) = n.checked_add(1) else {
              break 'slow;
            };
            *n = m;
            next!()
          }
          Code::Call => {
            let to = slot!(ins.a);
            let callee = pc.byte_offset(ins.b as i32 as isize);
            let header = &*callee.sub(1);
            if sp == vm.room.sp_end || to.wrapping_byte_add(header.a as usize) > vm.room.end {
              break 'slow;
            }
            std::ptr::write(sp, Activation { pc, base });
            sp = sp.add(1);
            vm.sp = sp;
            base = to;
            pc = callee;
            spend!(i64::from(header.c));
            continue 'run;
          }
          Code::Return => returns!(slot!(ins.b)),
          Code::TakeSlot => {
            let to = slot!(ins.a);
            let Var::Table(entries) = &*place!(ins.b) else {
              break 'slow;
            };
            let Some(item) = entries.slot(ins.c as usize) else {
              break 'slow;
            };
            if item.is_plain() && (*to).is_plain() {
              std::ptr::copy_nonoverlapping(item, to, 1);
            } else {
              copy_into(to, item);
            }
            next!()
          }
          Code::SetSlot => {
            let from = place!(ins.b);
            if METERED && vm.sized
              || !set_slot_into(place!(ins.a), from, ins.x != 0, ins.c as usize)
            {
              break 'slow;
            }
            next!()
          }
          _ => {}
        }
        // The same value again: with `DIRECT` the two are one jump.
        match ins.code {
          Code::ReturnAny => returns!(place!(ins.b)),
          Code::SubInt => int!(checked_sub, as_int!(ins.c)),
          Code::MulInt => int!(checked_mul, as_int!(ins.c)),
          Code::MulIntI => int!(checked_mul, Some(i64::from(ins.c as i32))),
          Code::ModIntI => {
            let Var::Int(x) = &*slot!(ins.b) else {
              break 'slow;
            };
            // Above zero; the narrow division is the fast one.
            let z = match u32::try_from(*x) {
              Ok(x) => i64::from(x % ins.c.max(1)),
              Err(_) => *x % i64::from(ins.c.max(1)),
            };
            std::ptr::write(slot!(ins.a), Var::Int(z));
            next!()
          }
          Code::AddFloat => float!(+, as_float!(ins.c)),
          Code::AddFloatK => float!(+, Some(constant!(ins.c))),
          Code::SubFloat => float!(-, as_float!(ins.c)),
          Code::MulFloat => float!(*, as_float!(ins.c)),
          Code::MulFloatK => float!(*, Some(constant!(ins.c))),
          Code::DivFloat => float!(/, as_float!(ins.c)),
          Code::LessInt => when_int!(<, as_int!(ins.b)),
          Code::LessEqualInt => when_int!(<=, as_int!(ins.b)),
          Code::MoreInt => when_int!(>, as_int!(ins.b)),
          Code::MoreEqualInt => when_int!(>=, as_int!(ins.b)),
          Code::LessFloat => when_float!(<, as_float!(ins.b)),
          Code::LessEqualFloat => when_float!(<=, as_float!(ins.b)),
          Code::MoreFloat => when_float!(>, as_float!(ins.b)),
          Code::MoreEqualFloat => when_float!(>=, as_float!(ins.b)),
          Code::LessFloatK => when_float!(<, Some(constant!(ins.b))),
          Code::LessEqualFloatK => when_float!(<=, Some(constant!(ins.b))),
          Code::MoreFloatK => when_float!(>, Some(constant!(ins.b))),
          Code::MoreEqualFloatK => when_float!(>=, Some(constant!(ins.b))),
          Code::Jump => jump!(),
          Code::LoopTest => {
            let Var::Int(n) = &mut *slot!(ins.a) else {
              break 'slow;
            };
            if *n > 0 {
              *n -= 1;
              next!()
            }
            jump!()
          }
          Code::JumpTrue | Code::JumpFalse => {
            let Var::Bool(b) = &*place!(ins.a) else {
              break 'slow;
            };
            if *b == (ins.code == Code::JumpTrue) {
              jump!()
            }
            next!()
          }
          Code::Assign => {
            let (to, from) = (place!(ins.a), place!(ins.b));
            if !(*to).is_plain() || !copy_plain(to, from) {
              copy_into(to, from);
            }
            next!()
          }
          Code::Move => {
            let (to, from) = (place!(ins.a), place!(ins.b));
            if !(*to).is_plain() || !copy_plain(to, from) {
              move_into(to, from);
            }
            next!()
          }
          Code::Lend => {
            std::ptr::copy_nonoverlapping(place!(ins.b), slot!(ins.a), 1);
            next!()
          }
          Code::Drop => {
            let slot = slot!(ins.a);
            if !(*slot).is_plain() {
              release(slot);
            }
            next!()
          }
          Code::Arith => {
            let (x, y) = (&*place!(ins.b), &*place!(ins.c));
            let op = BIN_OPS[ins.x as usize & 3];
            let to = slot!(ins.a);
            match (x, y) {
              (Var::Int(x), Var::Int(y)) => {
                let Some(z) = op.int(*x, *y) else {
                  break 'slow;
                };
                std::ptr::write(to, Var::Int(z));
              }
              (Var::Float(x), Var::Float(y)) => {
                let z = op.f64(*x, *y);
                std::ptr::write(to, Var::Float(z));
              }
              _ if vectors_into(op, x, y, to) => {}
              _ => break 'slow,
            }
            next!()
          }
          Code::AddFloat4 => {
            let (Var::Float4(x), Var::Float4(y)) = (&*slot!(ins.b), &*place!(ins.c)) else {
              break 'slow;
            };
            let z = [x[0] + y[0], x[1] + y[1], x[2] + y[2], x[3] + y[3]];
            std::ptr::write(slot!(ins.a), Var::Float4(Float4(z)));
            next!()
          }
          Code::Compare => {
            let holds = match (&*place!(ins.b), &*place!(ins.c)) {
              (Var::Int(x), Var::Int(y)) => CMPS[ins.x as usize & 3].holds(x.cmp(y)),
              _ => break 'slow,
            };
            std::ptr::write(slot!(ins.a), Var::Bool(holds));
            next!()
          }
          Code::JumpCompare => {
            let holds = match (&*place!(ins.a), &*place!(ins.b)) {
              (Var::Int(x), Var::Int(y)) => CMPS[ins.x as usize & 3].holds(x.cmp(y)),
              _ => break 'slow,
            };
            if holds {
              jump!()
            }
            next!()
          }
          Code::JumpEqual => {
            let equal = match (&*place!(ins.a), &*place!(ins.b)) {
              (Var::Int(x), Var::Int(y)) => x == y,
              (Var::Bool(x), Var::Bool(y)) => x == y,
              _ if METERED && vm.sized => break 'slow,
              (x, y) => {
                let equal = values::values_equal(x, y);
                if ins.x & BORROWED != 0 {
                  std::ptr::write(slot!(ins.a), Var::None);
                }
                equal
              }
            };
            if equal == (ins.x & 1 != 0) {
              jump!()
            }
            next!()
          }
          Code::Take => {
            let to = slot!(ins.a);
            let (from, key) = (place!(ins.b), place!(ins.c));
            let (Var::Seq(items), Var::Int(i)) = (&*from, &*key) else {
              if take_key_into(to, from, key) {
                next!()
              }
              break 'slow;
            };
            // A negative index is past the end of any sequence.
            if *i as u64 >= items.len() as u64 {
              break 'slow;
            }
            let item = items.as_ptr().add(*i as usize);
            if (*item).is_plain() && (*to).is_plain() {
              std::ptr::copy_nonoverlapping(item, to, 1);
            } else {
              copy_into(to, item);
            }
            next!()
          }
          Code::TakeLent | Code::TakeSlotLent => {
            let entry = match (&*place!(ins.b), ins.code) {
              (Var::Table(entries), Code::TakeSlotLent) => entries.slot(ins.c as usize),
              (Var::Table(entries), _) => match &*place!(ins.c) {
                Var::String(key) => Some(entries.get(key).unwrap_or(&NOTHING_THERE)),
                _ => None,
              },
              (Var::Seq(items), Code::TakeLent) => match &*place!(ins.c) {
                Var::Int(i) => usize::try_from(*i).ok().and_then(|i| items.get(i)),
                _ => None,
              },
              _ => None,
            };
            let Some(entry) = entry else {
              break 'slow;
            };
            take_lent(slot!(ins.a), entry, place!(ins.b), ins.x);
            next!()
          }
          Code::Push => {
            let from = place!(ins.b);
            // A plain value onto a sequence nothing shares, with room.
            if (*from).is_plain()
              && !METERED
              && let Var::Seq(items) = &mut *place!(ins.a)
              && let Some(items) = std::sync::Arc::get_mut(items)
              && items.len() < items.capacity()
            {
              // There is room: `Vec::push` would bring its way to grow into
              // the loop, and registers with it.
              let len = items.len();
              std::ptr::write(items.as_mut_ptr().add(len), std::ptr::read(from));
              items.set_len(len + 1);
              next!()
            }
            if METERED || !push_into(place!(ins.a), from, ins.x != 0) {
              break 'slow;
            }
            next!()
          }
          Code::SetKey => {
            let (table, from, key) = (place!(ins.a), place!(ins.b), place!(ins.c));
            if METERED || !set_key_into(table, from, ins.x != 0, key) {
              break 'slow;
            }
            next!()
          }
          Code::Nop => next!(),
          Code::End | Code::Stop => {
            let from = place!(ins.b);
            vm.output = if ins.x != 0 {
              std::mem::replace(&mut *from, Var::None)
            } else {
              copy(&*from)
            };
            leave!(Exit::Done(ins.c as usize))
          }
          Code::Make if !(METERED && vm.sized) => {
            make(vm, ins, base);
            next!()
          }
          Code::Assert => {
            let (value, wanted) = (place!(ins.a), place!(ins.b));
            let equal = match (&*value, &*wanted) {
              (Var::Int(x), Var::Int(y)) => x == y,
              _ if METERED && vm.sized => break 'slow,
              (x, y) => values::values_equal(x, y),
            };
            if equal != (ins.x & 1 != 0) {
              break 'slow;
            }
            if ins.x & BORROWED != 0 {
              std::ptr::write(slot!(ins.a), Var::None);
            }
            next!()
          }
          Code::Expect => {
            let (to, from) = (slot!(ins.a), slot!(ins.b));
            if from.cast::<u8>().read() != ins.x & !ENDS || !(*to).is_plain() {
              break 'slow;
            }
            copy_plain(to, from);
            next!()
          }
          Code::Equal if !(METERED && vm.sized) => {
            let to = slot!(ins.a);
            let equal = match (&*place!(ins.b), &*place!(ins.c)) {
              _ if !(*to).is_plain() => break 'slow,
              (Var::Int(x), Var::Int(y)) => x == y,
              (Var::Bool(x), Var::Bool(y)) => x == y,
              _ => break 'slow,
            };
            std::ptr::write(to, Var::Bool(equal != (ins.x != 0)));
            next!()
          }
          Code::ToFloat | Code::ToInt => {
            let to = slot!(ins.a);
            let number = match (&*slot!(ins.b), ins.code) {
              _ if !(*to).is_plain() => break 'slow,
              (Var::Int(n), Code::ToFloat) => Var::Float(*n as f64),
              // Well inside what an Int holds.
              (Var::Float(n), Code::ToInt) if n.abs() < 9e15 => Var::Int(*n as i64),
              _ if METERED => break 'slow,
              // A text, most often: the shard's.
              _ => {
                (vm.pc, vm.base) = (pc, base);
                if !leaf_into(vm, ins, base) {
                  return Exit::Failed;
                }
                next!()
              }
            };
            std::ptr::write(to, number);
            next!()
          }
          Code::ArithRest => {
            let (x, y) = (place!(ins.b), place!(ins.c));
            if !arith_rest_into(BIN_OPS[ins.x as usize], x, y, slot!(ins.a)) {
              break 'slow;
            }
            next!()
          }
          Code::Text if !(METERED && vm.sized) => {
            match text(vm, ins, base) {
              Ok(value) => assign(&mut *slot!(ins.a), value),
              Err(err) => {
                vm.error = Some(err);
                leave!(Exit::Failed);
              }
            }
            next!()
          }
          Code::Leaf if !METERED => {
            (vm.pc, vm.base) = (pc, base);
            if !leaf_into(vm, ins, base) {
              return Exit::Failed;
            }
            next!()
          }
          Code::Generic if !METERED => {
            (vm.pc, vm.base) = (pc, base);
            if !general_into(vm, ins, base) {
              return Exit::Failed;
            }
            next!()
          }
          Code::Equal
          | Code::Text
          | Code::Leaf
          | Code::Generic
          | Code::Make
          | Code::CallOut
          | Code::Site
          | Code::Body => {
            break 'slow;
          }
          _ => unreachable!("told apart above"),
        }
      }
      let step = slow(vm, ins, pc, base, rest);
      if step.pc.is_null() {
        // `slow` left `vm` where it stopped.
        return match vm.stopped {
          Some(at) => Exit::Done(at),
          None => Exit::Failed,
        };
      }
      (pc, base, sp) = (step.pc, vm.base, vm.sp);
      if METERED {
        rest = step.rest;
        spend!(0);
      }
    }
  }
}

const BIN_OPS: [BinOp; 7] = [
  BinOp::Add,
  BinOp::Subtract,
  BinOp::Multiply,
  BinOp::Divide,
  BinOp::Mod,
  BinOp::Max,
  BinOp::Min,
];
const CMPS: [Cmp; 4] = [Cmp::Less, Cmp::LessEqual, Cmp::More, Cmp::MoreEqual];

/// Copies a value that owns nothing, over one that owns nothing; `false`
/// for any other. An Int or a Float goes as its tag and its number: a slot
/// just written that way is read back the same way, since reading both at
/// once waits for the two writes to land (`docs/runtime-recovery.md` §7.1).
///
/// # Safety
/// Both address slots; what `to` holds is given up.
#[inline(always)]
unsafe fn copy_plain(to: *mut Var, from: *const Var) -> bool {
  // SAFETY: `Var` is `repr(u8)`: its tag comes first, and these two hold
  // their eight bytes at the same place after it.
  unsafe {
    let tag = from.cast::<u8>().read();
    if tag == INT || tag == FLOAT {
      let bits = from.cast::<u64>().add(1).read();
      to.cast::<u8>().write(tag);
      to.cast::<u64>().add(1).write(bits);
      return true;
    }
    if !(*from).is_plain() {
      return false;
    }
    if let Var::Bool(b) = &*from {
      std::ptr::write(to, Var::Bool(*b));
    } else {
      std::ptr::copy(from, to, 1);
    }
  }
  true
}

/// The entry of a key a table does not have.
static NOTHING_THERE: Var = Var::None;

/// The tags of a Bool, an Int and a Float (`tests::tags`).
const BOOL: u8 = 1;
const INT: u8 = 2;
const FLOAT: u8 = 3;

// What the loop does to values that own storage: small functions of their
// own, so that it keeps its registers, and a copy or a release does not pay
// for `slow`'s second dispatch.

/// `*to = copy of *from`, releasing what `to` held.
#[inline(never)]
unsafe fn copy_into(to: *mut Var, from: *const Var) {
  // SAFETY: two Places, Sole.
  unsafe { assign_copy_owning(to, from) }
}

/// Ends `Code::TakeLent` and `Code::TakeSlotLent`: `entry` to `to`, lent or
/// copied, and the loan `from` holds, if it does, over.
#[inline(always)]
unsafe fn take_lent(to: *mut Var, entry: *const Var, from: *mut Var, x: u8) {
  // SAFETY: Places, Sole. `entry` is inside what `from` holds or lends, and
  // is read before either is written. A loan in `from` ends here (Loans).
  unsafe {
    let value = if x & LENDS != 0 {
      std::ptr::read(entry)
    } else {
      copy(&*entry)
    };
    if x & BORROWED != 0 {
      std::ptr::write(from, Var::None);
    }
    // What the temporary held was lent, or nothing to release.
    if x & LENDS != 0 {
      std::ptr::write(to, value);
    } else {
      assign(&mut *to, value);
    }
  }
}

/// `*to = *from`, taken, releasing what `to` held.
#[inline(never)]
unsafe fn move_into(to: *mut Var, from: *mut Var) {
  // SAFETY: two Places, Sole.
  unsafe {
    let value = std::mem::replace(&mut *from, Var::None);
    assign(&mut *to, value);
  }
}

/// The entry of the table `from` under a String `key`, or none, to `to`;
/// `false` for anything else.
#[inline(never)]
unsafe fn take_key_into(to: *mut Var, from: *const Var, key: *const Var) -> bool {
  // SAFETY: Places, Sole; the entry is copied before `to`, which may hold the
  // table, is written.
  unsafe {
    let (Var::Table(table), Var::String(key)) = (&*from, &*key) else {
      return false;
    };
    let entry = table.get(key).map_or(Var::None, copy);
    assign(&mut *to, entry);
    true
  }
}

/// `Code::SetSlot` and `Code::SetKey` without a meter; `false` when `to`
/// holds no table, or no such entry.
#[inline(never)]
unsafe fn set_slot_into(to: *mut Var, from: *mut Var, takes: bool, slot: usize) -> bool {
  // SAFETY: Places, Sole; `from` is not `to`: the translator copies a table
  // that goes into itself first.
  unsafe {
    let Var::Table(table) = &mut *to else {
      return false;
    };
    let Some(entry) = table.slot_mut(slot) else {
      return false;
    };
    if !entry.is_plain() || !copy_plain(entry, from) {
      assign(entry, read(from, takes));
    }
    true
  }
}

#[inline(never)]
unsafe fn set_key_into(to: *mut Var, from: *mut Var, takes: bool, key: *const Var) -> bool {
  // SAFETY: as `set_slot_into`.
  unsafe {
    let (Var::Table(table), Var::String(key)) = (&mut *to, &*key) else {
      return false;
    };
    table.set(key, read(from, takes));
    true
  }
}

/// The value at `from`, or, unless it is taken, a copy of it.
#[inline(always)]
unsafe fn read(from: *mut Var, takes: bool) -> Var {
  // SAFETY: a Place, Sole, and no constant if it is taken.
  unsafe {
    if takes {
      std::mem::replace(&mut *from, Var::None)
    } else {
      copy(&*from)
    }
  }
}

/// `Code::Push`; `false` when `to` holds no sequence.
#[inline(never)]
unsafe fn push_into(to: *mut Var, from: *mut Var, takes: bool) -> bool {
  // SAFETY: as `set_slot_into`.
  unsafe {
    let Var::Seq(items) = &mut *to else {
      return false;
    };
    seq_mut(items).push(read(from, takes));
    true
  }
}

/// Arithmetic on two vectors of one size, as `math::arith` does it; `false`
/// for anything else. `to` may be where one of them is.
#[inline(never)]
unsafe fn vectors_into(op: BinOp, x: *const Var, y: *const Var, to: *mut Var) -> bool {
  let each = |a: f32, b: f32| op.f32(a, b);
  // SAFETY: Places; both are read before `to` is written, which holds nothing
  // to release (an operand, or a plain slot).
  unsafe {
    let result = match (&*x, &*y) {
      (Var::Float2(x), Var::Float2(y)) => Var::float2(each(x[0], y[0]), each(x[1], y[1])),
      (Var::Float3(x), Var::Float3(y)) => {
        Var::float3(each(x[0], y[0]), each(x[1], y[1]), each(x[2], y[2]))
      }
      (Var::Float4(x), Var::Float4(y)) => Var::float4(
        each(x[0], y[0]),
        each(x[1], y[1]),
        each(x[2], y[2]),
        each(x[3], y[3]),
      ),
      _ => return false,
    };
    std::ptr::write(to, result);
  }
  true
}

#[inline(never)]
unsafe fn release(slot: *mut Var) {
  // SAFETY: a Place, Sole.
  unsafe { assign(&mut *slot, Var::None) }
}

/// Arithmetic of the Float instructions when a side is an Int, which counts
/// as the Float it is; `false` for anything else.
#[inline(never)]
unsafe fn mixed_into(vm: &Vm<'_>, ins: &Ins, base: *mut Var) -> bool {
  // SAFETY: Places; both are read before `a` is written, a plain slot.
  unsafe {
    // The number at `c`, and whether it is an Int.
    let right = match ins.code {
      Code::AddFloatK | Code::MulFloatK => Some((vm.float(ins.c), ins.x != 0)),
      _ => match &*vm.place(base, ins.c) {
        Var::Int(n) => Some((*n as f64, true)),
        Var::Float(n) => Some((*n, false)),
        _ => None,
      },
    };
    let (x, y) = match (&*vm.place(base, ins.b), right) {
      (Var::Int(x), Some((y, false))) => (*x as f64, y),
      (Var::Float(x), Some((y, _))) => (*x, y),
      // Two Ints make an Int: the kind was wrong.
      _ => return false,
    };
    let op = match ins.code {
      Code::AddFloatK | Code::AddFloat => BinOp::Add,
      Code::MulFloatK | Code::MulFloat => BinOp::Multiply,
      Code::SubFloat => BinOp::Subtract,
      _ => BinOp::Divide,
    };
    std::ptr::write(base.byte_add(ins.a as usize), Var::Float(op.f64(x, y)));
  }
  true
}

/// `Code::ArithRest`, on two Ints or two Floats; `false` for anything else.
#[inline(never)]
unsafe fn arith_rest_into(op: BinOp, x: *const Var, y: *const Var, to: *mut Var) -> bool {
  // SAFETY: as `vectors_into`.
  unsafe {
    let result = match (&*x, &*y) {
      (Var::Int(x), Var::Int(y)) => match op.int(*x, *y) {
        Some(z) => Var::Int(z),
        None => return false,
      },
      (Var::Float(x), Var::Float(y)) => Var::Float(op.f64(*x, *y)),
      _ => return false,
    };
    std::ptr::write(to, result);
  }
  true
}

/// `Code::Leaf` without a meter; `false` with `Vm::error` set.
#[inline(never)]
unsafe fn leaf_into(vm: &mut Vm<'_>, ins: &Ins, base: *mut Var) -> bool {
  // SAFETY: the caller's.
  match unsafe { activate_leaf(vm, ins, base) } {
    Ok(()) => true,
    Err(err) => {
      vm.error = Some(err);
      false
    }
  }
}

/// Activates the leaf shard of the instruction at `Vm::pc`.
#[inline(always)]
unsafe fn activate_leaf(vm: &Vm<'_>, ins: &Ins, base: *mut Var) -> Result<()> {
  // SAFETY: Running and Places. The input and the output may be one slot, so
  // both go as pointers; a leaf that may write its input's slot gets a copy.
  unsafe {
    let Op::Leaf(leaf, _) = &vm.instruction().op else {
      unreachable!("a leaf's instruction")
    };
    let frames = vm.frames(base);
    let mut lent = LeafFrames {
      frames: &frames,
      locals: leaf.locals as usize,
      meter: vm.meter,
    };
    let from = vm.place(base, ins.b);
    let to = base.byte_add(ins.a as usize);
    // The temporary is read once.
    let owned = ins.b == vm.temp();
    if !leaf.binds() || owned {
      return leaf.activate(&mut lent, from, owned, to);
    }
    // It may write the slot its input is in: the input is its own.
    let mut own = copy(&*from);
    leaf.activate(&mut lent, &raw mut own, true, to)
  }
}

/// `Code::Generic` without a meter; `false` with
/// `Vm::error` set.
#[inline(never)]
unsafe fn general_into(vm: &mut Vm<'_>, ins: &Ins, base: *mut Var) -> bool {
  // SAFETY: Running and Places; the value is made before `a` is written.
  unsafe {
    match general(vm, ins, base) {
      Ok(value) => {
        assign(&mut *base.cast::<u8>().add(ins.a as usize).cast(), value);
        true
      }
      Err(err) => {
        vm.error = Some(err);
        false
      }
    }
  }
}

/// What a constructor of `count` entries costs an evaluation.
fn pay_for<'a>(
  meter: &Meter,
  count: usize,
  entry: impl Fn(usize) -> Option<&'a Var>,
) -> Result<()> {
  meter.allocate(count * size_of::<Var>())?;
  (0..count).filter_map(entry).try_for_each(|v| meter.nest(v))
}

/// The operands of a constructor, and what it makes.
unsafe fn operands<'a>(vm: &Vm<'a>, ins: &Ins) -> (&'a [Ref], u32) {
  // SAFETY: the running program's, alive for the run.
  let lists: &'a [u32] = unsafe { &(&*vm.program).lists };
  let at = ins.c as usize;
  (&lists[at + 2..][..lists[at] as usize], lists[at + 1])
}

/// `Code::Text`.
#[inline(never)]
unsafe fn text(vm: &Vm<'_>, ins: &Ins, base: *mut Var) -> Result<Var> {
  // SAFETY: Places, only read.
  unsafe {
    let (operands, _) = operands(vm, ins);
    let items = operands.iter().map(|from| &*vm.place(base, *from));
    if ins.x != 0 {
      crate::shards::text::join(items, "")
    } else {
      data::format(items)
    }
  }
}

/// `Code::Make`. A sequence of the same length, or a table of the same
/// shape, that nothing else holds is overwritten in place: the value the
/// constructor replaces, or the one its slot is about to lose, which no
/// operand reads.
#[inline(never)]
unsafe fn make(vm: &Vm<'_>, ins: &Ins, base: *mut Var) {
  use std::sync::Arc;
  // SAFETY: Places, Sole. What is overwritten in place nothing else holds, and
  // no operand reads it (`old`; the translator's `reuse`).
  unsafe {
    let (operands, makes) = operands(vm, ins);
    let shape = (makes != SEQUENCE).then(|| Shape::from_raw(makes));
    let to = base.cast::<u8>().add(ins.a as usize).cast::<Var>();
    let old = if ins.b != NOTHING {
      vm.place(base, ins.b)
    } else if ins.x != 0 {
      to
    } else {
      std::ptr::null_mut()
    };
    if !old.is_null() {
      let slots = match (&mut *old, shape) {
        (Var::Seq(items), None) => Arc::get_mut(items).map(|items| {
          if items.len() != operands.len() {
            items.clear();
            items.resize_with(operands.len(), || Var::None);
          }
          &mut items[..]
        }),
        (Var::Table(table), Some(shape)) => table.unique_slots(shape),
        _ => None,
      };
      if let Some(slots) = slots {
        for (slot, from) in slots.iter_mut().zip(operands) {
          if *from == NOTHING {
            continue;
          }
          let from = vm.place(base, *from);
          if !slot.is_plain() || !copy_plain(slot, from) {
            copy_into(slot, from);
          }
        }
        if old != to {
          move_into(to, old);
        }
        return;
      }
      if old != to {
        release(old);
      }
    }
    // An entry kept is the replaced table's (`Code::Make`).
    let kept = |i: usize| match &*to {
      Var::Table(table) => table.slot(i).map_or(Var::None, copy),
      _ => Var::None,
    };
    let read = |(i, from): (usize, &Ref)| match *from {
      NOTHING => kept(i),
      from => copy(&*vm.place(base, from)),
    };
    let new = match shape {
      None => {
        let mut items = Vec::with_capacity(operands.len());
        for operand in operands.iter().enumerate() {
          items.push(read(operand));
        }
        Var::seq(items)
      }
      Some(shape) => {
        // One allocation, filled in place.
        let mut slots = Arc::<[Var]>::new_uninit_slice(operands.len());
        let uninit = Arc::get_mut(&mut slots).expect("just allocated");
        for (slot, operand) in uninit.iter_mut().zip(operands.iter().enumerate()) {
          slot.write(read(operand));
        }
        // One slot per operand, each written.
        Var::from_table(Table::with_slots(shape, slots.assume_init()))
      }
    };
    assign(&mut *to, new);
  }
}

/// Whether what is left pays for the instruction at `Vm::pc`, up to where it
/// can fail; `Vm::error` if not.
#[cold]
#[inline(never)]
unsafe fn affordable(vm: &mut Vm<'_>) -> bool {
  // SAFETY: Running.
  let at = unsafe { vm.at() };
  if vm.rest + i64::from(at.tail) >= i64::from(at.lead) {
    return true;
  }
  (vm.error, vm.counted) = (Some(vm.meter.expect("a limit").exhausted()), true);
  false
}

/// The value an instruction wrote, against the type compose gave it.
#[cfg(any(debug_assertions, feature = "output-checks"))]
unsafe fn check(vm: &Vm<'_>, ins: &Ins) -> Result<()> {
  let writes = matches!(
    ins.code,
    Code::AddInt
      | Code::AddIntI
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
      | Code::ToInt
      | Code::ToFloat
      | Code::Expect
      | Code::Text
      | Code::Leaf
      | Code::Compare
      | Code::Equal
      | Code::Take
      | Code::TakeSlot
      | Code::Generic
      | Code::Make
  );
  if !writes {
    return Ok(());
  }
  // SAFETY: Running and Places.
  unsafe {
    let (name, ty) = &vm.instruction().check;
    crate::shards::leaf::check_output(name, *ty, &*vm.place(vm.base, ins.a))
  }
}

impl Vm<'_> {
  /// The flow's own instruction behind the one at `pc`.
  unsafe fn instruction(&self) -> &Instruction {
    // SAFETY: only the flow's end has none, and it never asks.
    unsafe { &*self.home().ir.add(self.at().pc as usize) }
  }

  /// The Float at a byte of the constants.
  unsafe fn float(&self, at: u32) -> f64 {
    // SAFETY: the running code's.
    unsafe { *self.consts.byte_add(at as usize).cast::<f64>() }
  }

  /// The right-hand operand of arithmetic or a comparison, as written: a
  /// number that is part of `ins` is one again.
  unsafe fn right(&self, ins: &Ins, base: *mut Var) -> Var {
    // SAFETY: Running and Places, only read.
    unsafe {
      match ins.code {
        Code::AddIntI => {
          let n = i64::from(ins.c as i32);
          match &self.instruction().op {
            Op::Arith(BinOp::Subtract, ..) => Var::Int(-n),
            _ => Var::Int(n),
          }
        }
        Code::MulIntI | Code::ModIntI => Var::Int(i64::from(ins.c as i32)),
        Code::AddFloatK | Code::MulFloatK | Code::Arith | Code::ArithRest => {
          // As the flow has it: an Int may be a Float among the constants.
          match &self.instruction().op {
            Op::Arith(_, crate::shards::Operand::Const(v), _) => v.clone(),
            _ => copy(&*self.place(base, ins.c)),
          }
        }
        Code::LessIntI
        | Code::LessEqualIntI
        | Code::MoreIntI
        | Code::MoreEqualIntI
        | Code::EqualIntI
        | Code::NotEqualIntI => Var::Int(i64::from(ins.b as i32)),
        Code::LessFloatK | Code::LessEqualFloatK | Code::MoreFloatK | Code::MoreEqualFloatK => {
          Var::Float(self.float(ins.b))
        }
        code if code::jumps(code) => copy(&*self.place(base, ins.b)),
        _ => copy(&*self.place(base, ins.c)),
      }
    }
  }
}

/// Every instruction in full: what the loop leaves (values that own
/// storage, other kinds of number, failures), and those it never does.
///
/// # Safety
/// As `execute`: `pc`, `base` and `rest` are its state, `ins` is at `pc`.
#[cold]
#[inline(never)]
unsafe fn slow(vm: &mut Vm<'_>, ins: &Ins, pc: *const Ins, base: *mut Var, rest: i64) -> Step {
  (vm.pc, vm.base, vm.rest) = (pc, base, rest);
  // SAFETY: the caller's: Running, Places, Sole.
  unsafe {
    let jump = || Step {
      pc: pc.byte_offset(ins.c as i32 as isize),
      rest: rest - i64::from(ins.fuel),
    };
    let next = Step {
      pc: pc.add(1),
      rest,
    };
    macro_rules! tri {
      ($e:expr) => {
        match $e {
          Ok(v) => v,
          Err(err) => {
            vm.error = Some(err);
            return FAILED;
          }
        }
      };
    }
    // The same for what counted on the meter: `rest` keeps the count.
    macro_rules! count {
      ($e:expr) => {
        match $e {
          Ok(v) => v,
          Err((err, more)) => {
            vm.rest -= more as i64;
            vm.error = Some(err);
            return FAILED;
          }
        }
      };
    }
    let to = |r: Ref| base.cast::<u8>().add(r as usize).cast::<Var>();
    match ins.code {
      Code::AddInt
      | Code::AddIntI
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
      | Code::ArithRest => {
        let Op::Arith(op, ..) = vm.instruction().op else {
          unreachable!("arithmetic")
        };
        let lhs = &*vm.place(base, ins.b);
        let result = tri!(math::arith(op, op.name(), lhs, &vm.right(ins, base)));
        // A number: over one, or over nothing to release.
        assign(&mut *to(ins.a), result);
      }
      Code::Compare => {
        let lhs = &*vm.place(base, ins.b);
        let ordering = tri!(crate::shards::compare(lhs, vm.right(ins, base)));
        let holds = CMPS[ins.x as usize & 3].holds(ordering);
        assign(&mut *to(ins.a), Var::Bool(holds));
      }
      Code::LessInt
      | Code::LessEqualInt
      | Code::MoreInt
      | Code::MoreEqualInt
      | Code::LessIntI
      | Code::LessEqualIntI
      | Code::MoreIntI
      | Code::MoreEqualIntI
      | Code::LessFloat
      | Code::LessEqualFloat
      | Code::MoreFloat
      | Code::MoreEqualFloat
      | Code::LessFloatK
      | Code::LessEqualFloatK
      | Code::MoreFloatK
      | Code::MoreEqualFloatK
      | Code::JumpCompare => {
        let lhs = &*vm.place(base, ins.a);
        let ordering = tri!(crate::shards::compare(lhs, vm.right(ins, base)));
        let cmp = match ins.code {
          Code::LessInt | Code::LessIntI | Code::LessFloat | Code::LessFloatK => Cmp::Less,
          Code::LessEqualInt
          | Code::LessEqualIntI
          | Code::LessEqualFloat
          | Code::LessEqualFloatK => Cmp::LessEqual,
          Code::MoreInt | Code::MoreIntI | Code::MoreFloat | Code::MoreFloatK => Cmp::More,
          Code::MoreEqualInt
          | Code::MoreEqualIntI
          | Code::MoreEqualFloat
          | Code::MoreEqualFloatK => Cmp::MoreEqual,
          _ => CMPS[ins.x as usize & 3],
        };
        if cmp.holds(ordering) {
          return jump();
        }
      }
      Code::Equal | Code::EqualIntI | Code::NotEqualIntI | Code::JumpEqual => {
        let lhs = if ins.code == Code::Equal {
          ins.b
        } else {
          ins.a
        };
        let number = Var::Int(i64::from(ins.b as i32));
        let rhs = match ins.code {
          Code::EqualIntI | Code::NotEqualIntI => &number,
          Code::JumpEqual => &*vm.place(base, ins.b),
          _ => &*vm.place(base, ins.c),
        };
        let lhs = &*vm.place(base, lhs);
        let mut rest = rest;
        if let Some(meter) = vm.meter {
          rest = count!(metered(vm, meter, || {
            meter.traverse(lhs)?;
            meter.traverse(rhs)
          }))
          .1;
        }
        let equal = values::values_equal(lhs, rhs);
        let jumps = match ins.code {
          Code::Equal => {
            assign(&mut *to(ins.a), Var::Bool(equal != (ins.x != 0)));
            false
          }
          Code::EqualIntI => equal,
          Code::NotEqualIntI => !equal,
          _ => equal == (ins.x & 1 != 0),
        };
        if ins.code != Code::Equal && ins.x & BORROWED != 0 {
          std::ptr::write(to(ins.a), Var::None);
        }
        let step = if jumps { jump() } else { next };
        return Step {
          pc: step.pc,
          rest: step.rest + (rest - vm.rest),
        };
      }
      Code::JumpTrue | Code::JumpFalse => tri!(Err(Error::Activation(
        "predicate did not output a Bool".into()
      ))),
      Code::LoopTest | Code::LoopBack => {
        tri!(Err(Error::Activation("Repeat: times is not an Int".into())))
      }
      Code::Inc => {
        let Var::Int(_) = &*vm.place(base, ins.a) else {
          tri!(Err(Error::Activation("Inc: variable is not an Int".into())))
        };
        tri!(Err(Error::Activation("Inc: integer overflow".into())))
      }
      Code::TakeLent | Code::TakeSlotLent => {
        // A number of a vector, or a failure.
        let from = vm.place(base, ins.b);
        let taken = if ins.code == Code::TakeLent {
          tri!(data::take_value(&*from, &*vm.place(base, ins.c)))
        } else {
          tri!(data::take_slot(&*from, ins.c as usize))
        };
        take_lent(to(ins.a), &raw const taken, from, ins.x & !LENDS);
      }
      Code::Take => {
        let (value, key) = (&*vm.place(base, ins.b), &*vm.place(base, ins.c));
        let taken = tri!(data::take_value(value, key));
        assign(&mut *to(ins.a), taken);
      }
      Code::TakeSlot => {
        let taken = tri!(data::take_slot(&*vm.place(base, ins.b), ins.c as usize));
        assign(&mut *to(ins.a), taken);
      }
      Code::SetSlot | Code::SetKey => {
        let number = Var::Int(i64::from(ins.c));
        let key = match ins.code {
          Code::SetSlot => &number,
          _ => &*vm.place(base, ins.c),
        };
        let (table, value) = (vm.place(base, ins.a), &*vm.place(base, ins.b));
        // One entry of a table made anew (`Code::SetSlot`): what making it
        // costs.
        if let (Some(meter), Op::TableMake(_, operands)) = (vm.meter, &vm.instruction().op) {
          let entry = |i| match &*table {
            _ if i == ins.c as usize => Some(value),
            Var::Table(table) => table.slot(i),
            _ => None,
          };
          let (_, rest) = count!(metered(vm, meter, || {
            pay_for(meter, operands.len(), entry)
          }));
          tri!(data::set_entry(&mut *table, key, value, None));
          return Step { pc: next.pc, rest };
        }
        let set = |meter| data::set_entry(&mut *table, key, value, meter);
        let Some(meter) = vm.meter else {
          tri!(set(None));
          return next;
        };
        let (_, rest) = count!(metered(vm, meter, || set(Some(meter))));
        return Step { pc: next.pc, rest };
      }
      Code::Push => {
        let (target, value) = (vm.place(base, ins.a), vm.place(base, ins.b));
        let mut next = next;
        if let Some(meter) = vm.meter {
          let push = || inline::meter_push(meter, &*target, &*value);
          next.rest = count!(metered(vm, meter, push)).1;
        }
        let value = copy(&*value);
        let Var::Seq(items) = &mut *target else {
          tri!(Err(Error::Activation(
            "Push: the variable is not a sequence".into()
          )))
        };
        seq_mut(items).push(value);
        return next;
      }
      Code::Text => {
        let meter = vm.meter.expect("the loop runs the others");
        let (value, rest) = count!(metered(vm, meter, || {
          let mut bytes = 0;
          for from in operands(vm, ins).0 {
            bytes += meter.traverse(&*vm.place(base, *from))?;
          }
          meter.allocate(bytes)?;
          text(vm, ins, base)
        }));
        assign(&mut *to(ins.a), value);
        return Step { pc: next.pc, rest };
      }
      Code::Make => {
        let meter = vm.meter.expect("the loop runs the others");
        let (_, rest) = count!(metered(vm, meter, || {
          let (operands, _) = operands(vm, ins);
          pay_for(meter, operands.len(), |i| match operands[i] {
            NOTHING => match &*to(ins.a) {
              Var::Table(table) => table.slot(i),
              _ => None,
            },
            from => Some(&*vm.place(base, from)),
          })
        }));
        make(vm, ins, base);
        return Step { pc: next.pc, rest };
      }
      Code::Leaf | Code::ToInt | Code::ToFloat | Code::Expect => {
        let mut next = next;
        if let Some(meter) = vm.meter {
          let leaf = || activate_leaf(vm, ins, base);
          next.rest = count!(metered(vm, meter, leaf)).1;
        } else {
          tri!(activate_leaf(vm, ins, base));
        }
        if ins.code == Code::Expect && ins.x & ENDS != 0 {
          assign(&mut *to(ins.b), Var::None);
        }
        return next;
      }
      Code::Assert => {
        let (value, wanted) = (&*vm.place(base, ins.a), &*vm.place(base, ins.b));
        let mut next = next;
        if let Some(meter) = vm.meter {
          next.rest = count!(metered(vm, meter, || {
            meter.traverse(value)?;
            meter.traverse(wanted)
          }))
          .1;
        }
        let equal = ins.x & 1 != 0;
        if values::values_equal(value, wanted) != equal {
          let err = crate::shards::checks::assertion_failed(equal, value, wanted);
          vm.error = Some(err);
          return FAILED;
        }
        if ins.x & BORROWED != 0 {
          std::ptr::write(to(ins.a), Var::None);
        }
        return next;
      }
      Code::Generic => {
        let meter = vm.meter.expect("the loop runs the others");
        let (value, rest) = count!(metered(vm, meter, || general(vm, ins, base)));
        assign(&mut *to(ins.a), value);
        return Step { pc: next.pc, rest };
      }
      Code::Call => {
        // The activation or its slots do not fit: more room, then again.
        let header = &*pc.byte_offset(ins.b as i32 as isize).sub(1);
        let reach = (ins.a + header.a) as usize / size_of::<Var>();
        let stack = vm.stack.as_mut().expect("a call runs on the stack");
        let (sp, moved) = match stack.grow(vm.sp, base, reach) {
          Ok(room) => room,
          Err(depth) => {
            let engine = vm.engine.expect("made the outermost call");
            let image = engine.flat().image();
            let name = image.bodies[header.b as usize].name();
            vm.error = Some(crate::stackless::recursion_limit(
              name,
              stack.limit(),
              depth,
            ));
            return FAILED;
          }
        };
        if let Some(meter) = vm.meter {
          meter.note_depth(stack.depth(sp) + 1);
        }
        (vm.sp, vm.base) = (sp, moved);
        let room = &mut vm.room;
        (room.sp_end, room.end) = (stack.sp_end(), stack.end());
        return Step { pc, rest };
      }
      Code::CallOut => return call_out(vm, ins, pc, base, rest),
      Code::Return | Code::ReturnAny => return give_back(vm, ins, base, rest),
      Code::Copy
      | Code::Assign
      | Code::Move
      | Code::Drop
      | Code::Lend
      | Code::Nop
      | Code::Jump
      | Code::End
      | Code::Stop
      | Code::Site
      | Code::Body => unreachable!("never fails, or never runs"),
    }
    next
  }
}

/// Runs something that counts on the meter itself, at `Vm::pc`; returns its
/// result, and what is left of the fuel after it.
unsafe fn metered<T>(
  vm: &Vm<'_>,
  meter: &Meter,
  run: impl FnOnce() -> Result<T>,
) -> std::result::Result<(T, i64), (Error, u64)> {
  // SAFETY: Running.
  unsafe {
    vm.pay(vm.at().lead);
    let before = meter.fuel_used();
    let result = run();
    let more = meter.fuel_used() - before;
    // Its share stays counted, whether it succeeded or not.
    match result {
      Ok(value) => Ok((value, vm.rest - more as i64)),
      Err(err) => Err((err, more)),
    }
  }
}

/// What the flow's own instruction makes of its input, for the operations
/// with no register code of their own.
unsafe fn general(vm: &Vm<'_>, ins: &Ins, base: *mut Var) -> Result<Var> {
  // SAFETY: Running and Places, only read.
  unsafe {
    let frames = vm.frames(base);
    let slot = |b: &crate::compose::Binding| &*frames.slot(*b);
    let instruction = vm.instruction();
    let from = vm.place(base, ins.b);
    let value = &*from;
    match &instruction.op {
      Op::Count => inline::count(value, vm.meter).map(Var::Int),
      Op::IterLen(kind) => iterate::iter_len(value, *kind).map(Var::Int),
      Op::Element(i, kind) => iterate::element(value, slot(i), *kind),
      Op::EntryKey(i) => iterate::entry_key(value, slot(i)),
      Op::Rebuild(source, filter) => {
        if let (Some(meter), Var::Seq(items)) = (vm.meter, value) {
          // A table's output holds an entry (key and value) per item; a
          // sequence's, a value.
          let each = match slot(source) {
            Var::Table(_) => size_of::<(std::sync::Arc<str>, Var)>(),
            _ => size_of::<Var>(),
          };
          meter.allocate(items.len() * each)?;
        }
        iterate::rebuild(slot(source), value, *filter)
      }
      Op::TakePath(keys) => Ok(data::take_lenient(value, keys.as_seq().unwrap_or(&[]))),
      _ => unreachable!("an operation with its own instruction"),
    }
  }
}

/// A call from the engine's frame: everything it can reach is resolved, or
/// the engine makes it on frames.
#[inline(never)]
unsafe fn call_out(vm: &mut Vm<'_>, ins: &Ins, pc: *const Ins, base: *mut Var, rest: i64) -> Step {
  // SAFETY: Running and Places. The new frame is the stack's, with the slots
  // the body addresses (`Stack::start`); its first slots are the arguments',
  // spare until now, and are written without looking. The image is not
  // changed before this frame's code runs on (`Flat::image`).
  unsafe {
    let at = site(vm.program, pc).pc as usize;
    let engine = vm.engine.expect("code with a call runs in the engine");
    // A run that locates its failure calls on frames, which record where it
    // passed; what it spends is the same.
    let body = if vm.meter.is_some_and(|m| m.locating) {
      None
    } else {
      engine.link(at)
    };
    let image = engine.flat().image();
    let body = body.map(|i| &image.bodies[i]);
    let input = vm.place(base, ins.a);
    let take = || {
      if ins.a == NOTHING {
        Var::None
      } else if ins.a == vm.temp() {
        std::mem::replace(&mut *input, Var::None)
      } else {
        copy(&*input)
      }
    };
    let Some(body) = body.filter(|b| b.mesh <= vm.mesh_len) else {
      let value = take();
      (vm.stopped, vm.output) = (Some(at), value);
      return FAILED;
    };
    let depth = engine.depth();
    if depth >= engine.max_depth() {
      let err = crate::stackless::recursion_limit(body.name(), engine.max_depth(), depth);
      vm.error = Some(err);
      return FAILED;
    }
    let input = take();
    // A compose-time evaluation records how deep it went.
    let watched = vm.meter.is_some_and(|m| !m.at_run_time());
    if let Some(meter) = vm.meter {
      meter.note_depth(depth + 1);
    }
    let frames = vm.frames(base);
    let stack = vm.stack.get_or_insert_with(|| engine.flat().take_stack());
    let slots = stack.start(body.reach, depth + 1, engine.max_depth(), watched);
    vm.sp = stack.first();
    vm.room = Room {
      sp_end: stack.sp_end(),
      end: stack.end(),
      reach: body.reach,
    };
    let arguments = &engine.call(at).args;
    for (i, argument) in arguments.iter().enumerate() {
      std::ptr::write(slots.add(i), copy(&*frames.operand(argument)));
    }
    std::ptr::write(slots.add(arguments.len()), input);
    std::ptr::write(vm.sp, Activation { pc, base });
    vm.sp = vm.sp.add(1);
    // The image's code, until the call returns to this frame.
    vm.program = &raw const image.program;
    vm.consts = image.program.consts.as_ptr();
    vm.base = slots;
    let code = image.program.code.as_ptr().add(body.entry);
    Step {
      pc: code,
      rest: rest - i64::from((*code.sub(1)).c),
    }
  }
}

/// A return that has something to release, or a value that owns storage.
#[inline(never)]
unsafe fn give_back(vm: &mut Vm<'_>, ins: &Ins, base: *mut Var, rest: i64) -> Step {
  // SAFETY: Running, inside a call: `sp` has an activation, and the call
  // instruction and the frame in it are its caller's.
  unsafe {
    let caller = *vm.sp.sub(1);
    let call = &*caller.pc;
    let outermost = call.code == Code::CallOut;
    let framed = &raw const (*vm.framed).program;
    let site = site(if outermost { framed } else { vm.program }, caller.pc);
    let from = vm.place(base, ins.b);
    let output = if (*from).is_plain() {
      std::ptr::read(from)
    } else if ins.b & KIND_MASK == FRAME && ins.b as usize / size_of::<Var>() >= site.slots as usize
    {
      std::mem::replace(&mut *from, Var::None)
    } else {
      // An argument is the caller's to end; a mesh slot or a constant keeps
      // its own.
      copy(&*from)
    };
    if ins.x & RELEASES != 0 {
      let lists = &(&*vm.program).lists;
      let at = ins.a as usize;
      for slot in &lists[at + 1..][..lists[at] as usize] {
        assign(&mut *base.add(*slot as usize), Var::None);
      }
    }
    if call.x & RELEASES != 0 {
      stack::end_arguments(base, site);
    }
    let to = &mut *caller.base.byte_add(call.c as usize);
    if call.x & OWNS != 0 {
      assign(to, output);
    } else {
      std::ptr::write(to, output);
    }
    vm.sp = vm.sp.sub(1);
    vm.base = caller.base;
    if outermost {
      vm.program = framed;
      vm.consts = (&*framed).consts.as_ptr();
    }
    Step {
      pc: caller.pc.add(2),
      rest: rest - i64::from(call.fuel),
    }
  }
}

#[cfg(test)]
mod tests;
