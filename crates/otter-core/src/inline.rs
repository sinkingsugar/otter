//! The instructions compose lowers a flow to, before the register code the
//! VM runs (`crate::vm`): one accumulator, one operation each. Flattening a
//! composite and inlining a call move these around (`compose.rs`); nothing
//! executes them. An instruction is also the unit of fuel, and what a
//! failure is located at.

use std::any::{Any, TypeId};
use std::marker::PhantomData;
use std::sync::Arc;

use crate::compose::Binding;
use crate::compose_time::Meter;
use crate::error::{Error, Result};
use crate::shard::CompiledNode;
use crate::shards::Operand;
use crate::shards::checks;
use crate::shards::data;
use crate::shards::iterate::LoopKind;
use crate::shards::leaf::{self, LeafShard};
use crate::shards::math::{self, BinOp};
use crate::shards::seqs;
use crate::shards::values;
use crate::types::{Shape, Type};
use crate::var::{Var, assign, copy};

/// Opaque internal optimization hook. Ordinary shards use the default `None`.
#[doc(hidden)]
pub struct InlineOp(pub(crate) Op);

/// What compose knows of a value's type, as far as choosing an instruction
/// goes. A hint: the instruction checks the values it finds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
  /// May own storage, or nothing is known.
  Any,
  /// Owns no storage.
  Plain,
  Int,
  Float,
  Float4,
}

impl Kind {
  pub(crate) fn of(ty: Type) -> Kind {
    if ty == Type::int() {
      Kind::Int
    } else if ty == Type::float() {
      Kind::Float
    } else if ty == Type::float4() {
      Kind::Float4
    } else if ty.is_scalar() {
      Kind::Plain
    } else {
      Kind::Any
    }
  }
}

#[derive(Clone)]
pub(crate) enum Op {
  Fallback,
  Const(Var),
  Get(Binding),
  /// With what the slot holds, by its declared type, and whether nothing
  /// but this code reads or writes it: no shard, no child flow.
  Set(Binding, Kind, bool),
  /// `Update` of a key of the table a slot holds, by its place in key
  /// order.
  SetSlot(Binding, u32),
  /// `Update` of a key it finds or adds.
  SetKey(Box<(Binding, Operand)>),
  Inc(Binding),
  /// With what it outputs.
  Take(Operand, Kind),
  /// A literal key resolved on a fixed table (golden path §7.3).
  TakeSlot(usize, Kind),
  /// Passes the value through (`Keep`: its slot was set at frame creation).
  Pass,
  /// Control flow of a composite lowered to flat code at compose (`Repeat`,
  /// `While`, `When`, `If`): an unconditional jump to an instruction index.
  Jump(u32),
  /// Jumps when the value is `false`; a non-Bool value is an error.
  JumpIfNot(u32),
  /// Jumps when the value is `true`; a non-Bool value is an error.
  JumpIf(u32),
  /// A loop counter in a hidden slot: at zero jumps to the given end,
  /// otherwise counts down and falls through into the body.
  LoopTest(Binding, u32),
  Push(Binding),
  /// `AppendTo` of a String variable.
  Append(Binding),
  SeqMake(Vec<Operand>),
  /// A struct table: its shape and one operand per slot, in key order.
  TableMake(Shape, Vec<Operand>),
  /// Arithmetic under the shared numeric rule (`math::arith`), with what
  /// it outputs.
  Arith(BinOp, Operand, Kind),
  /// An ordered comparison of numbers, with what its input is.
  Compare(Cmp, Operand, Kind),
  /// The language's equality (`Is`, or `IsNot` when negated).
  Equal(bool, Operand),
  /// Fails unless the value equals the operand (`Assert.Is`), or if it does
  /// (`Assert.IsNot`, `false`).
  Assert(bool, Operand),
  /// `Count`. A function looping over its input counts it, and without
  /// this its call could not be inlined.
  Count,
  /// A call to a straight-line body from a stateless, non-recursive site.
  VmCall,
  /// Any other call that can run on the flat stack (`stackless::flat`): a
  /// recursive site, or a call to a function that reaches one. When it
  /// cannot run there the run stops before it and the engine enters the
  /// frame, as at a `Fallback`.
  CallFlat,
  /// Ends the value lifetime of a slot an inlined call wrote (its input,
  /// an argument, a local of the callee): the slot is unset, so the
  /// caller's next mutation of a collection it shared is not a copy. A
  /// value the accumulator still reads moves into it.
  Clear(Binding),
  /// A lenient path (`t.a.0?`, `data::TakePath`): each key in turn, none
  /// as soon as one cannot apply. The keys as a sequence value: an `Arc`
  /// of its own would give `Op`'s drop another case.
  TakePath(Var),
  /// The iteration shards' loops (`shards::iterate`, lowered by
  /// `ComposeCtx::flatten`): the length of the collection, checked to be
  /// one, when the loop starts.
  IterLen(LoopKind),
  /// Element (a table's value) at the index in the slot, of the collection.
  Element(Binding, LoopKind),
  /// The index name's value at the index in the slot: the index for a
  /// sequence, the key for a table.
  EntryKey(Binding),
  /// What a `Map` (`false`) or `Filter` (`true`) over a table or a
  /// dynamic input outputs, from the collection in the slot and what the
  /// loop collected (`iterate::rebuild`).
  Rebuild(Binding, bool),
  /// Activates a leaf shard without an instruction of its own, and what it
  /// outputs.
  Leaf(LeafCall, Kind),
}

/// A leaf shard the VM activates (`shards::runs_in_vm`): it keeps no state,
/// so there is nothing to instantiate or clean up, has no effects, never
/// suspends and always outputs a value.
#[derive(Clone)]
pub struct LeafCall {
  /// `activate` of the shard type `compiled` belongs to.
  run: RunLeaf,
  /// The compile output, inside `node`.
  compiled: *const (),
  /// Held, so that `compiled` lasts as long as this does, wherever the
  /// instruction is copied to. Calling through it instead made conversions
  /// 10 % slower (docs/runtime-recovery.md §8).
  _node: Arc<dyn CompiledNode>,
  /// Where the frame its bindings address starts: past the caller's slots in
  /// code inlined from a callee.
  pub(crate) locals: u32,
  /// Whether `compiled` can hold a binding.
  binds: bool,
  /// What it does, when the VM has an instruction for the usual case.
  pub(crate) convert: Option<Convert>,
}

/// The leaf shards the VM knows: conversions of numbers, which it does itself
/// (anything else they are given goes to the shard), and texts made
/// of a sequence, which it need not build first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Convert {
  Int,
  Float,
  /// `ExpectInt`, `ExpectFloat` and `ExpectBool`: a value of this kind is
  /// its own result.
  ExpectInt,
  ExpectFloat,
  ExpectBool,
  /// `ToString`.
  Text,
  /// `String.Format`.
  Format,
  /// `String.Join` with nothing between.
  Join,
}

// SAFETY: `compiled` addresses a `Send + Sync` value (`LeafShard::Compiled`)
// that is never changed, and that `_node` owns.
unsafe impl Send for LeafCall {}
// SAFETY: as above.
unsafe impl Sync for LeafCall {}

impl LeafCall {
  /// Whether it can address slots, by bindings only it knows.
  pub(crate) fn binds(&self) -> bool {
    self.binds
  }

  /// Activates the shard on `input`, which nothing reads afterwards when
  /// `owned`; its output is assigned to `output`, which may be where the
  /// input is.
  ///
  /// # Safety
  /// `input` and `output` are slots, or a value nothing else changes
  /// meanwhile.
  pub(crate) unsafe fn activate(
    &self,
    frames: &mut LeafFrames<'_>,
    input: *mut Var,
    owned: bool,
    output: *mut Var,
  ) -> Result<()> {
    // SAFETY: the caller's; `run` and `compiled` were made for each other
    // (`new`), and `_node` keeps the latter.
    unsafe { (self.run)(self.compiled, frames, input, owned, output) }
  }

  pub(crate) fn new(node: &Arc<dyn CompiledNode>) -> Option<LeafCall> {
    let form = node.vm_leaf()?;
    Some(LeafCall {
      run: form.run,
      compiled: form.compiled,
      _node: node.clone(),
      locals: 0,
      binds: form.binds,
      convert: form.convert,
    })
  }
}

/// How the VM activates a leaf shard (`CompiledNode::vm_leaf`), as long as
/// its node lasts.
pub struct LeafForm<'a> {
  run: RunLeaf,
  compiled: *const (),
  binds: bool,
  convert: Option<Convert>,
  node: PhantomData<&'a ()>,
}

type RunLeaf = unsafe fn(*const (), &mut LeafFrames<'_>, *mut Var, bool, *mut Var) -> Result<()>;

impl<'a> LeafForm<'a> {
  pub(crate) fn of<L: LeafShard>(compiled: &'a L::Compiled) -> Option<LeafForm<'a>> {
    /// SAFETY: as `activate`; `compiled` is an `L::Compiled`.
    unsafe fn run<L: LeafShard>(
      compiled: *const (),
      frames: &mut LeafFrames<'_>,
      input: *mut Var,
      owned: bool,
      output: *mut Var,
    ) -> Result<()> {
      // SAFETY: a zero-sized type without a drop has one value and nothing
      // in it (checked in `of`); the rest is the caller's.
      let flow = unsafe {
        let state = &mut *std::ptr::NonNull::<L::State>::dangling().as_ptr();
        let compiled = &*compiled.cast::<L::Compiled>();
        if owned {
          L::activate_owned(compiled, state, frames, &mut *input)?
        } else {
          L::activate(compiled, state, frames, &*input)?
        }
      };
      let crate::shard::Flow::Next(value) = flow else {
        return Err(Error::Activation(format!(
          "{} left its flow from inside the VM (a bug in the shard)",
          L::DESC.name
        )));
      };
      // SAFETY: the read of the input ended with the activation.
      unsafe { assign(&mut *output, value) };
      Ok(())
    }
    if TypeId::of::<L::State>() != TypeId::of::<()>() {
      return None;
    }
    Some(LeafForm {
      node: PhantomData,
      run: run::<L>,
      compiled: std::ptr::from_ref(compiled).cast(),
      binds: size_of::<L::Compiled>() != 0,
      convert: {
        let id = TypeId::of::<L>();
        let separator = (compiled as &dyn Any).downcast_ref::<Operand>();
        if id == TypeId::of::<values::Pure<values::ToIntOp>>() {
          Some(Convert::Int)
        } else if id == TypeId::of::<values::Pure<values::ToFloatOp>>() {
          Some(Convert::Float)
        } else if values::expects::<values::ExpectIntK>(id) {
          Some(Convert::ExpectInt)
        } else if values::expects::<values::ExpectFloatK>(id) {
          Some(Convert::ExpectFloat)
        } else if values::expects::<values::ExpectBoolK>(id) {
          Some(Convert::ExpectBool)
        } else if id == TypeId::of::<values::Pure<values::ToStringOp>>() {
          Some(Convert::Text)
        } else if id == TypeId::of::<data::StringFormat>() {
          Some(Convert::Format)
        } else if id == TypeId::of::<crate::shards::text::Join>()
          && matches!(separator, Some(Operand::Const(Var::String(s))) if s.is_empty())
        {
          Some(Convert::Join)
        } else {
          None
        }
      },
    })
  }
}

/// The frames of a run, for a leaf the VM activates.
pub(crate) struct LeafFrames<'a> {
  pub frames: &'a Frames,
  /// Where the leaf's own frame starts among the locals.
  pub locals: usize,
  pub meter: Option<&'a Meter>,
}

impl LeafFrames<'_> {
  fn binding(&self, binding: Binding) -> Binding {
    match binding {
      Binding::Local(i) => Binding::Local(i + self.locals),
      mesh => mesh,
    }
  }
}

impl crate::instance::Frames for LeafFrames<'_> {
  fn get(&self, binding: Binding) -> Var {
    // SAFETY: a checked slot of the run's frames; no reference into them
    // is live while a leaf runs (its input is its own).
    unsafe { copy(&*self.frames.slot(self.binding(binding))) }
  }

  fn set(&mut self, binding: Binding, value: Var) {
    // SAFETY: as `get`.
    unsafe { assign(&mut *self.frames.slot(self.binding(binding)), value) }
  }
}

impl crate::instance::LeafCtx for LeafFrames<'_> {
  fn instance(&self) -> crate::instance::InstanceId {
    unreachable!("a shard without effects asks for no instance")
  }

  fn iteration(&self) -> u64 {
    unreachable!("a shard without effects asks for no iteration")
  }

  fn meter(&self) -> Option<&Meter> {
    self.meter
  }
}

/// Whether a flow's code runs through the VM from start to end: no node
/// activates through its shard. A call site (`VmCall`) and the jumps of a
/// flattened composite count as code; a composite that keeps its frames,
/// and a leaf without a VM form, is a `Fallback`.
pub(crate) fn straight_line(code: &[Instruction]) -> bool {
  code
    .iter()
    .all(|i| !matches!(i.op, Op::Fallback | Op::CallFlat))
}

/// Whether a body's code can run on the flat stack, if everything it calls
/// can: straight-line code, recursive sites included.
pub(crate) fn flat_code(code: &[Instruction]) -> bool {
  code.iter().all(|i| !matches!(i.op, Op::Fallback))
}

/// Whether a flow's code is one run that needs nothing from the engine:
/// straight-line, without a call site.
pub(crate) fn leaf_code(code: &[Instruction]) -> bool {
  code
    .iter()
    .all(|i| !matches!(i.op, Op::Fallback | Op::VmCall | Op::CallFlat))
}

/// Which ordering a comparison instruction tests for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cmp {
  Less,
  LessEqual,
  More,
  MoreEqual,
}

impl Cmp {
  pub(crate) fn holds(self, o: std::cmp::Ordering) -> bool {
    match self {
      Cmp::Less => o.is_lt(),
      Cmp::LessEqual => o.is_le(),
      Cmp::More => o.is_gt(),
      Cmp::MoreEqual => o.is_ge(),
    }
  }

  /// The comparison that holds when this one does not (NaN is an error
  /// before either).
  pub(crate) fn negated(self) -> Cmp {
    match self {
      Cmp::Less => Cmp::MoreEqual,
      Cmp::LessEqual => Cmp::More,
      Cmp::More => Cmp::LessEqual,
      Cmp::MoreEqual => Cmp::Less,
    }
  }
}

impl Op {
  /// The instruction's kind, for tests and diagnostics.
  pub(crate) fn name(&self) -> &'static str {
    match self {
      Op::Fallback => "fallback",
      Op::Const(_) => "const",
      Op::Get(Binding::Local(_)) => "get-local",
      Op::Get(Binding::Mesh(_)) => "get-mesh",
      Op::Set(..) => "set",
      Op::SetSlot(..) => "set-slot",
      Op::SetKey(_) => "set-key",
      Op::Inc(_) => "inc",
      Op::Take(..) => "take",
      Op::TakeSlot(..) => "take-slot",
      Op::Push(_) => "push",
      Op::Append(_) => "append",
      Op::SeqMake(_) => "seq-make",
      Op::TableMake(..) => "table-make",
      Op::Arith(..) => "arith",
      Op::Compare(..) => "compare",
      Op::Equal(..) => "equal",
      Op::Assert(..) => "assert",
      Op::Count => "count",
      Op::Pass => "pass",
      Op::VmCall => "vm-call",
      Op::CallFlat => "call-flat",
      Op::Leaf(..) => "leaf",
      Op::Jump(_) => "jump",
      Op::JumpIfNot(_) => "jump-if-not",
      Op::JumpIf(_) => "jump-if",
      Op::LoopTest(..) => "loop-test",
      Op::Clear(_) => "clear",
      Op::TakePath(_) => "take-path",
      Op::IterLen(_) => "iter-len",
      Op::Element(..) => "element",
      Op::EntryKey(_) => "entry-key",
      Op::Rebuild(..) => "rebuild",
    }
  }

  /// Whether the instruction may run under a value limit
  /// (docs/run-limits.md §2): what it allocates, copies and reads is of a
  /// fixed size, or it charges the meter for it first. One nobody looked at
  /// says `false`, and a wire with it is refused.
  pub(crate) fn audited(&self) -> bool {
    match self {
      // Of a fixed size: a value is copied by counting a reference.
      Op::Const(_)
      | Op::Get(_)
      | Op::Set(..)
      | Op::Inc(_)
      | Op::TakeSlot(..)
      | Op::Pass
      | Op::Jump(_)
      | Op::JumpIfNot(_)
      | Op::JumpIf(_)
      | Op::LoopTest(..)
      | Op::Arith(..)
      | Op::Compare(..)
      | Op::Clear(_)
      | Op::IterLen(_)
      | Op::Element(..)
      | Op::EntryKey(_) => true,
      // Charged, by what `vm::code::audit` says of its register code.
      Op::SetSlot(..)
      | Op::SetKey(_)
      | Op::Take(..)
      | Op::TakePath(_)
      | Op::Push(_)
      | Op::Append(_)
      | Op::SeqMake(_)
      | Op::TableMake(..)
      | Op::Equal(..)
      | Op::Assert(..)
      | Op::Count
      | Op::Rebuild(..) => true,
      // Charged for the stack or the frames, and the slots to release.
      Op::VmCall | Op::CallFlat => true,
      // The shard's list decides (`compose_time::eligible`).
      Op::Fallback | Op::Leaf(..) => true,
    }
  }

  pub(crate) fn get(binding: Binding) -> Self {
    Self::Get(binding)
  }

  /// A write whose slot's kind compose fills in when the flow is done.
  pub(crate) fn set(binding: Binding) -> Self {
    Self::Set(binding, Kind::Any, false)
  }
}

#[derive(Clone)]
pub(crate) struct Instruction {
  pub op: Op,
  #[cfg(any(debug_assertions, feature = "output-checks"))]
  pub check: (&'static str, Type),
}

impl Instruction {
  /// `input` and `output` are the types compose gave the operation.
  pub fn new(op: Option<InlineOp>, _name: &'static str, input: Type, output: Type) -> Self {
    let mut op = op.map_or(Op::Fallback, |v| v.0);
    match &mut op {
      Op::Compare(_, _, kind) => *kind = Kind::of(input),
      Op::Take(_, kind) | Op::TakeSlot(_, kind) | Op::Arith(_, _, kind) | Op::Leaf(_, kind) => {
        *kind = Kind::of(output)
      }
      _ => {}
    }
    Self {
      op,
      #[cfg(any(debug_assertions, feature = "output-checks"))]
      check: (_name, output),
    }
  }

  /// Points a jump at `target` (compose, when the target is known).
  pub(crate) fn retarget(&mut self, target: u32) {
    match &mut self.op {
      Op::Jump(t) | Op::JumpIfNot(t) | Op::JumpIf(t) | Op::LoopTest(_, t) => *t = target,
      _ => unreachable!("only a jump is retargeted"),
    }
  }

  /// Whether the instruction replaces the accumulator without reading it:
  /// the value before it is dead there.
  pub(crate) fn ignores_accumulator(&self) -> bool {
    matches!(self.op, Op::Const(_) | Op::Get(_) | Op::Inc(_))
  }

  /// The local this reads into the accumulator, when it does only that.
  pub(crate) fn reads_local(&self) -> Option<usize> {
    match self.op {
      Op::Get(Binding::Local(i)) => Some(i),
      _ => None,
    }
  }

  /// A jump's target; `None` for any other instruction.
  pub(crate) fn jump_target(&self) -> Option<u32> {
    match self.op {
      Op::Jump(t) | Op::JumpIfNot(t) | Op::JumpIf(t) | Op::LoopTest(_, t) => Some(t),
      _ => None,
    }
  }

  /// Offsets a jump target by `base`: the instruction moved into a parent
  /// flow's code at that index.
  pub(crate) fn relocate(&mut self, base: u32) {
    if let Some(target) = self.jump_target() {
      self.retarget(target + base);
    }
  }

  /// Visits every local slot the instruction addresses (mesh slots are
  /// left alone): how an inlined callee's code is moved onto the caller's
  /// frame.
  fn for_each_local(&mut self, f: &mut dyn FnMut(&mut usize)) {
    fn binding(b: &mut Binding, f: &mut dyn FnMut(&mut usize)) {
      if let Binding::Local(i) = b {
        f(i);
      }
    }
    fn operand(o: &mut Operand, f: &mut dyn FnMut(&mut usize)) {
      if let Operand::Bound(b) = o {
        binding(b, f);
      }
    }
    match &mut self.op {
      Op::Get(b)
      | Op::Set(b, ..)
      | Op::SetSlot(b, _)
      | Op::Inc(b)
      | Op::Push(b)
      | Op::Append(b)
      | Op::LoopTest(b, _)
      | Op::Clear(b)
      | Op::Element(b, _)
      | Op::EntryKey(b)
      | Op::Rebuild(b, _) => binding(b, f),
      Op::Take(o, _)
      | Op::Arith(_, o, _)
      | Op::Compare(_, o, _)
      | Op::Equal(_, o)
      | Op::Assert(_, o) => operand(o, f),
      Op::SetKey(at) => {
        binding(&mut at.0, f);
        operand(&mut at.1, f);
      }
      Op::SeqMake(ops) | Op::TableMake(_, ops) => {
        for o in ops {
          operand(o, f);
        }
      }
      Op::Fallback
      | Op::Const(_)
      | Op::TakeSlot(..)
      | Op::Leaf(..)
      | Op::Pass
      | Op::Count
      | Op::VmCall
      | Op::CallFlat
      | Op::TakePath(_)
      | Op::IterLen(_)
      | Op::Jump(_)
      | Op::JumpIfNot(_)
      | Op::JumpIf(_) => {}
    }
  }

  /// Moves every local slot the instruction addresses up by `base`.
  pub(crate) fn rebase_locals(&mut self, base: usize) {
    if let Op::Leaf(leaf, _) = &mut self.op {
      leaf.locals += u32::try_from(base).expect("a frame's slots fit u32");
    }
    self.for_each_local(&mut |i| *i += base);
  }

  /// Whether the instruction activates a leaf that may address slots only
  /// the leaf knows.
  pub(crate) fn may_mention_any(&self) -> bool {
    matches!(&self.op, Op::Leaf(leaf, ..) if leaf.binds)
  }

  /// Calls `f` with every local slot the instruction addresses, as far as
  /// it says (`may_mention_any`).
  pub(crate) fn visit_locals(&self, f: &mut dyn FnMut(usize)) {
    self.clone().for_each_local(&mut |i| f(*i));
  }

  /// Whether the instruction addresses local `slot`.
  pub(crate) fn mentions_local(&self, slot: usize) -> bool {
    let mut found = self.may_mention_any();
    self.visit_locals(&mut |i| found |= i == slot);
    found
  }
}

/// The operation of an arithmetic shard.
fn arithmetic(id: TypeId) -> Option<BinOp> {
  Some(match id {
    _ if id == TypeId::of::<leaf::Add>() => BinOp::Add,
    _ if id == TypeId::of::<math::Binary<math::SubOp>>() => BinOp::Subtract,
    _ if id == TypeId::of::<math::Binary<math::MulOp>>() => BinOp::Multiply,
    _ if id == TypeId::of::<math::Binary<math::DivOp>>() => BinOp::Divide,
    _ if id == TypeId::of::<math::Binary<math::ModOp>>() => BinOp::Mod,
    _ if id == TypeId::of::<math::Binary<math::MaxOp>>() => BinOp::Max,
    _ if id == TypeId::of::<math::Binary<math::MinOp>>() => BinOp::Min,
    _ => return None,
  })
}

/// Select by Rust implementation identity, never by a user-controlled name.
/// Only operations that need no activation state participate. Normal
/// lifecycle stays in nodes.
pub(crate) fn leaf<L: LeafShard>(c: &L::Compiled) -> Option<InlineOp> {
  let id = TypeId::of::<L>();
  let c = c as &dyn Any;
  let op = if id == TypeId::of::<leaf::Const>() {
    Op::Const(c.downcast_ref::<Var>()?.clone())
  } else if id == TypeId::of::<leaf::Get>() {
    // Only a plain read is an instruction; one with a default activates.
    match c.downcast_ref::<leaf::GetCode>()? {
      leaf::GetCode::Plain(b) => Op::get(*b),
      leaf::GetCode::Default { .. } => return None,
    }
  } else if id == TypeId::of::<leaf::VarDecl>() || id == TypeId::of::<leaf::Bind>() {
    Op::set(*c.downcast_ref::<Binding>()?)
  } else if id == TypeId::of::<leaf::Update>() {
    match c.downcast_ref::<leaf::UpdateCode>()? {
      leaf::UpdateCode::Whole(b) => Op::set(*b),
      leaf::UpdateCode::Slot(b, slot) => Op::SetSlot(*b, u32::try_from(*slot).ok()?),
      leaf::UpdateCode::Key(at) => Op::SetKey(at.clone()),
    }
  } else if id == TypeId::of::<leaf::Inc>() {
    Op::Inc(*c.downcast_ref::<Binding>()?)
  } else if id == TypeId::of::<leaf::Keep>() {
    Op::Pass
  } else if id == TypeId::of::<data::Take>() {
    match c.downcast_ref::<data::TakeCode>()? {
      data::TakeCode::Key(key) => Op::Take(key.clone(), Kind::Any),
      data::TakeCode::Slot(index) => Op::TakeSlot(*index, Kind::Any),
    }
  } else if id == TypeId::of::<data::SeqPattern>() {
    // On a sequence type, the length check is a read of the last position.
    match c.downcast_ref::<data::SeqPatternCode>()? {
      data::SeqPatternCode::Static(n) => {
        Op::Take(Operand::Const(Var::Int(*n as i64 - 1)), Kind::Any)
      }
      data::SeqPatternCode::Dynamic(_) => return None,
    }
  } else if id == TypeId::of::<data::TakePath>() {
    Op::TakePath(c.downcast_ref::<Var>()?.clone())
  } else if id == TypeId::of::<data::SeqMake>() {
    Op::SeqMake(c.downcast_ref::<Vec<Operand>>()?.clone())
  } else if id == TypeId::of::<data::TableMake>() {
    let code = c.downcast_ref::<data::TableCode>()?;
    Op::TableMake(code.shape, code.values.clone())
  } else if id == TypeId::of::<data::Push>() {
    Op::Push(*c.downcast_ref::<Binding>()?)
  } else if id == TypeId::of::<seqs::XPend<false>>() {
    let code = c.downcast_ref::<seqs::XPendCompiled>()?;
    Op::Append(code.text()?)
  } else if let Some(op) = arithmetic(id) {
    Op::Arith(op, c.downcast_ref::<Operand>()?.clone(), Kind::Any)
  } else if id == TypeId::of::<checks::Assert<true>>() {
    Op::Assert(true, c.downcast_ref::<Operand>()?.clone())
  } else if id == TypeId::of::<checks::Assert<false>>() {
    Op::Assert(false, c.downcast_ref::<Operand>()?.clone())
  } else if id == TypeId::of::<leaf::IsLess>() {
    Op::Compare(Cmp::Less, c.downcast_ref::<Operand>()?.clone(), Kind::Any)
  } else if id == TypeId::of::<leaf::IsMoreEqual>() {
    Op::Compare(
      Cmp::MoreEqual,
      c.downcast_ref::<Operand>()?.clone(),
      Kind::Any,
    )
  } else if id == TypeId::of::<values::Ordered<values::IsMoreSpec>>() {
    Op::Compare(Cmp::More, c.downcast_ref::<Operand>()?.clone(), Kind::Any)
  } else if id == TypeId::of::<values::Ordered<values::IsLessEqualSpec>>() {
    Op::Compare(
      Cmp::LessEqual,
      c.downcast_ref::<Operand>()?.clone(),
      Kind::Any,
    )
  } else if id == TypeId::of::<values::Equality<values::IsSpec>>() {
    Op::Equal(false, c.downcast_ref::<Operand>()?.clone())
  } else if id == TypeId::of::<values::Equality<values::IsNotSpec>>() {
    Op::Equal(true, c.downcast_ref::<Operand>()?.clone())
  } else if id == TypeId::of::<values::Pure<values::IsNoneOp>>() {
    Op::Equal(false, Operand::Const(Var::None))
  } else if id == TypeId::of::<values::Pure<values::IsNotNoneOp>>() {
    Op::Equal(true, Operand::Const(Var::None))
  } else if id == TypeId::of::<values::Pure<values::NotOp>>() {
    // Its input is a Bool, checked at compose.
    Op::Equal(false, Operand::Const(Var::Bool(false)))
  } else if id == TypeId::of::<values::Pure<values::CountOp>>() {
    Op::Count
  } else {
    return None;
  };
  Some(InlineOp(op))
}

/// `Op::Count`, charged to the meter in a compose-time evaluation as the
/// shard is.
pub(crate) fn count(value: &Var, meter: Option<&crate::compose_time::Meter>) -> Result<i64> {
  use values::PureOp;
  if let Var::Seq(items) = value {
    return Ok(items.len() as i64);
  }
  if let Some(meter) = meter {
    values::CountOp::meter(value, meter)?;
  }
  match values::CountOp::apply(value)? {
    Var::Int(n) => Ok(n),
    _ => unreachable!("Count outputs an Int"),
  }
}

/// The meter's side of a `Push` onto `target` (the sequence before the
/// push): the grown buffer within the value limit, and one element's bytes
/// charged, or the whole copy when the sequence is shared (it is copied
/// before it grows). Shared by the VM and the `Push` shard.
pub(crate) fn meter_push(meter: &Meter, target: &Var, pushed: &Var) -> Result<()> {
  let Var::Seq(items) = target else {
    return Ok(());
  };
  meter.nest(pushed)?;
  let bytes = (items.len() + 1) * size_of::<Var>();
  let shared = std::sync::Arc::strong_count(items) > 1;
  meter.grow(bytes, size_of::<Var>(), shared)
}

/// The slots a run addresses, as raw parts taken once from the exclusive
/// borrows the run was lent: a pointer into them stays good while others
/// are read and written.
#[derive(Clone, Copy)]
pub(crate) struct Frames {
  pub locals: *mut Var,
  pub locals_len: usize,
  pub mesh: *mut Var,
  pub mesh_len: usize,
}

impl Frames {
  /// A slot, checked.
  pub(crate) fn slot(&self, b: Binding) -> *mut Var {
    let (frame, len, index) = match b {
      Binding::Local(i) => (self.locals, self.locals_len, i),
      Binding::Mesh(i) => (self.mesh, self.mesh_len, i),
    };
    assert!(index < len, "inline binding outside its frame");
    // SAFETY: checked against the length of the exclusively borrowed frame.
    unsafe { frame.add(index) }
  }

  /// An operand's value: a constant, or what its slot holds.
  pub(crate) fn operand(&self, operand: &Operand) -> *const Var {
    match operand {
      Operand::Const(v) => v,
      Operand::Bound(b) => self.slot(*b),
    }
  }
}
