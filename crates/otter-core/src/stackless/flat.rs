//! Calls inside the VM (docs/runtime-recovery.md §3): code that cannot
//! suspend calls functions, recursively too, on a stack of plain values
//! (`vm::stack`) instead of engine frames.
//!
//! A call enters there from a frame's code (`Op::VmCall`, `Op::CallFlat`)
//! and leaves with the result or the failure; in between nothing but VM
//! instructions runs, so no instance is ever suspended, reloaded or saved
//! with an activation there. Everything the call can reach is resolved
//! before it starts (`Image`): if any of it cannot run there, none of it
//! does, and the engine runs the call on frames.

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use crate::function::{CallCompiled, CallTarget, CompiledFunction};
use crate::hash::HashMap;
use crate::inline::Op;
use crate::reload::{FunctionKey, FunctionRegistry, Revisions};
use crate::stackless::Control;
use crate::vm::code::{Program, takes_arguments_first};
use crate::vm::stack::Stack;

/// The code of every body calls from this mesh reached, each call pointed
/// at the code it calls. Bodies are only ever added, and only between runs;
/// then nothing points into the code but by index.
#[derive(Default)]
pub(crate) struct Image {
  pub program: Program,
  pub bodies: Vec<Body>,
  /// By body (`key`): its index, or `None` for a body that cannot run here,
  /// or calls one that cannot.
  known: HashMap<usize, Option<usize>>,
  /// Bodies refused, held so that their addresses stay theirs.
  refused: Vec<Arc<CompiledFunction>>,
}

pub(crate) struct Body {
  /// Its first instruction in the image.
  pub entry: usize,
  /// How many slots it addresses, of the stack and of the mesh.
  pub reach: usize,
  pub mesh: usize,
  /// Held: its instructions are what the code here stands for.
  function: Arc<CompiledFunction>,
}

impl Body {
  pub(crate) fn name(&self) -> &str {
    &self.function.def.name
  }
}

fn key(body: &Arc<CompiledFunction>) -> usize {
  Arc::as_ptr(body) as usize
}

impl Image {
  /// The index of `entry`, with everything it can call, resolved as the
  /// engine's call sites do (golden path §11): a recursive site in `table`,
  /// the mesh's, any other to the newest accepted body.
  fn body(
    &mut self,
    entry: Arc<CompiledFunction>,
    table: &FunctionRegistry,
    revisions: &Revisions,
  ) -> Option<usize> {
    if let Some(known) = self.known.get(&key(&entry)) {
      return *known;
    }
    // What is new, in the order it is added, known by the index it gets; and
    // the calls it makes: the caller here, the instruction, what it runs.
    let first = self.bodies.len();
    let mut found = vec![entry.clone()];
    let mut calls: Vec<(usize, usize, usize)> = Vec::new();
    self.known.insert(key(&entry), Some(first));
    let mut next = 0;
    let mut qualifies = true;
    while let Some(body) = found.get(next).filter(|_| qualifies).cloned() {
      qualifies = body.flat_ok && takes_arguments_first(&body);
      for (pc, instruction) in body.flow.code.iter().enumerate() {
        if !qualifies || !matches!(instruction.op, Op::CallFlat | Op::VmCall) {
          continue;
        }
        let Some((call, target)) = resolve(&body, table, pc, revisions) else {
          qualifies = false;
          continue;
        };
        qualifies = target.param_slots.len() == call.args.len();
        let index = first + found.len();
        match *self.known.entry(key(&target)).or_insert(Some(index)) {
          None => qualifies = false,
          Some(known) => {
            calls.push((next, pc, known));
            if known == index {
              found.push(target);
            }
          }
        }
      }
      next += 1;
    }
    if !qualifies {
      for body in &found {
        self.known.remove(&key(body));
      }
      self.known.insert(key(&entry), None);
      self.refused.push(entry);
      return None;
    }
    let mut calls = calls.into_iter().peekable();
    // By call instruction in the image, the body to point it at.
    let mut unresolved: Vec<(usize, usize)> = Vec::new();
    for (n, function) in found.into_iter().enumerate() {
      let added = self.program.add(&function, first + n);
      let mut sites = added.calls.into_iter().peekable();
      while let Some((_, pc, target)) = calls.next_if(|(caller, ..)| *caller == n) {
        // Compose may leave a call nothing reaches: it has no code.
        if let Some((at, _)) = sites.next_if(|(_, p)| *p == pc) {
          unresolved.push((at, target));
        }
      }
      self.bodies.push(Body {
        entry: added.entry,
        reach: added.reach,
        mesh: added.mesh,
        function,
      });
    }
    for (at, target) in unresolved {
      let (from, to) = (at as i64, self.bodies[target].entry as i64);
      let by = (to - from) * size_of::<crate::vm::code::Ins>() as i64;
      self.program.code[at].b = i32::try_from(by).expect("an image of 2 GiB") as u32;
    }
    if crate::SMALL {
      self.program.shrink();
      self.bodies.shrink_to_fit();
    }
    Some(first)
  }

  /// Forgets everything, keeping its buffers unless memory is short.
  fn clear(&mut self) {
    if crate::SMALL {
      *self = Image::default();
      return;
    }
    self.program.clear();
    self.bodies.clear();
    self.known.clear();
    self.refused.clear();
  }
}

/// The call at instruction `pc` of `body`, and what it runs.
fn resolve<'a>(
  body: &'a CompiledFunction,
  table: &FunctionRegistry,
  pc: usize,
  revisions: &Revisions,
) -> Option<(&'a CallCompiled, Arc<CompiledFunction>)> {
  let Control::Call(call) = body.flow.nodes.get(body.flow.node_at(pc))?.control()? else {
    return None;
  };
  let target = match &call.target {
    CallTarget::Lazy { key, .. } => table.get(key)?.clone(),
    CallTarget::Direct(direct) => selected(direct, revisions)?,
  };
  Some((call, target))
}

/// The newest accepted body of what a site was composed with.
pub(crate) fn selected(
  direct: &Arc<CompiledFunction>,
  revisions: &Revisions,
) -> Option<Arc<CompiledFunction>> {
  if revisions.revision == 0 {
    return Some(direct.clone());
  }
  revisions.select(&FunctionKey::of(direct))
}

/// A mesh's image and its flat stack, kept with its revisions.
pub(crate) struct Flat {
  /// The mesh's function table, where a call finds it without the
  /// activation's context.
  /// `None` until one is set: then no call runs here.
  table: Option<Arc<FunctionRegistry>>,
  image: RefCell<Image>,
  /// Changes whenever a site's index in the image may: never zero.
  epoch: Cell<u32>,
  /// Taken for the length of a run. A panic loses it.
  stack: Cell<Option<Box<Stack>>>,
  /// Calls that ran here, and that asked and were refused: tests check
  /// which path a program took.
  pub(crate) entered: Cell<u64>,
  pub(crate) refused: Cell<u64>,
  /// Every call runs on frames: what tests compare with.
  pub(crate) off: Cell<bool>,
}

impl Default for Flat {
  fn default() -> Flat {
    Flat {
      table: None,
      image: RefCell::default(),
      epoch: Cell::new(1),
      stack: Cell::default(),
      entered: Cell::default(),
      refused: Cell::default(),
      off: Cell::default(),
    }
  }
}

/// A site's body in the image, remembered (`Flat::epoch`).
#[derive(Clone, Copy, Default)]
pub(crate) struct Linked {
  epoch: u32,
  body: u32,
}

/// More bodies than this and all are dropped: a mesh that keeps composing
/// new wires does not keep every body it ever called.
const MAX_BODIES: usize = 4096;

impl Flat {
  /// The mesh's table from now on, after it composed something new or took
  /// a reload. What sites resolved to is forgotten with the old one: the
  /// image is always the current table's and the current revision's.
  pub(crate) fn set_table(&mut self, table: Arc<FunctionRegistry>) {
    self.table = Some(table);
    self.image.get_mut().clear();
    self.forget_links();
  }

  fn forget_links(&self) {
    self.epoch.set(self.epoch.get().wrapping_add(1).max(1));
  }

  pub(crate) fn table(&self) -> Option<&Arc<FunctionRegistry>> {
    self.table.as_ref()
  }

  /// The body `linked` stands for, if it still does.
  pub(crate) fn remembered(&self, linked: Linked) -> Option<usize> {
    (linked.epoch == self.epoch.get()).then_some(linked.body as usize)
  }

  /// The index of a body in the image, and what a site remembers of it.
  /// `entry` was resolved in the mesh's table.
  pub(crate) fn link(
    &self,
    entry: Arc<CompiledFunction>,
    revisions: &Revisions,
  ) -> Option<(usize, Linked)> {
    let table = self.table.as_ref()?;
    let mut image = self.image.borrow_mut();
    if image.bodies.len() + image.refused.len() >= MAX_BODIES {
      image.clear();
      self.forget_links();
    }
    let body = image.body(entry, table, revisions)?;
    let linked = Linked {
      epoch: self.epoch.get(),
      body: body as u32,
    };
    Some((body, linked))
  }

  /// The image, for a run. Nothing is added before the run ends, or calls
  /// out of its frame again: its code and bodies stay where they are.
  pub(crate) fn image(&self) -> std::cell::Ref<'_, Image> {
    self.image.borrow()
  }

  pub(crate) fn take_stack(&self) -> Box<Stack> {
    self.stack.take().unwrap_or_default()
  }

  pub(crate) fn put_stack(&self, mut stack: Box<Stack>) {
    stack.trim();
    self.stack.set(Some(stack));
  }
}
