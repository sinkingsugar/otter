//! Compose-time evaluation (`#( ... )`, docs/metaprogramming.md §2): its
//! budgets, the meter that enforces them while the engine runs, and the
//! native shards an evaluation may reach.
//!
//! An evaluation runs on the real engine in a temporary instance with no
//! mesh (`ComposeCtx::evaluate`). Purity does not imply termination, so it
//! is metered: fuel for the work done (one unit per engine dispatch and per
//! VM instruction, one per byte a native shard allocates, one per
//! [`TRAVERSAL_BYTES`] a shard reads through), a depth limit, a limit on
//! each value's size, checked before it is allocated or traversed, and a
//! limit on the result's size. Since every allocation is charged by its
//! size, everything an evaluation allocates together is bounded by its fuel.
//! Runtime code never meters: its VM counts down from a portion that never
//! ends (`crate::vm`), and the engine checks one `Option` per step.
//!
//! A mesh can be driven under the same meter at run time ([`Budget`],
//! `Mesh::tick_budgeted`): fuel, and a cancellation flag and deadline
//! checked every [`INTERRUPT_EVERY`] units, so even a loop that never
//! suspends can be stopped. It counts work only (no value limits, nothing
//! charged by size) unless the host asks for them
//! ([`RunBudget::limit_values`], docs/run-limits.md), as one that runs
//! programs it does not trust must; `Mesh::tick` never meters and is
//! unchanged by it.

use std::cell::Cell;
use std::time::Instant;

use crate::diagnostic::{Diagnostic, Phase};
use crate::error::{Error, Result};
use crate::shard::ShardType;
use crate::var::Var;

/// Fuel between two checks of a budgeted run's cancellation flag and
/// deadline: one unit is an engine dispatch or a VM instruction, so a
/// check (an atomic load and a clock read) costs well under a percent.
pub const INTERRUPT_EVERY: u64 = 4096;

/// A run-time budget: the limits of a run driven by `Mesh::tick_budgeted`.
/// Every activation then runs metered and fails when the fuel is spent,
/// or ends with `Error::Cancelled` once `cancel` is set or `deadline`
/// passes, checked every [`INTERRUPT_EVERY`] units of work, inside loops
/// that never suspend too.
#[derive(Clone, Debug, Default)]
pub struct Budget {
  /// Engine dispatches and VM instructions, plus what native shards charge;
  /// with [`RunBudget::limit_values`] also a unit for each byte allocated.
  pub fuel: Option<u64>,
  pub cancel: Option<crate::CancelToken>,
  pub deadline: Option<Instant>,
}

impl Budget {
  /// A run under this budget, its fuel counted from zero.
  pub fn start(&self) -> RunBudget {
    RunBudget {
      meter: Meter::runtime(self),
      counted: Default::default(),
    }
  }
}

/// A run's meter: pass it to every `Mesh::tick_budgeted` of the run.
pub struct RunBudget {
  pub(crate) meter: Meter,
  /// Under a value limit, the wires found to reach only shards that count,
  /// each with the mesh's revision it was looked at with.
  counted: std::cell::RefCell<Vec<(std::sync::Arc<crate::CompiledWire>, u64)>>,
}

impl RunBudget {
  /// The fuel the run has spent.
  pub fn fuel_used(&self) -> u64 {
    self.meter.fuel_used()
  }

  /// Limits values too: none is made larger than `bytes`, nor compared or
  /// printed, and each byte allocated costs a unit of fuel, before it is.
  /// Fuel alone does not bound memory: a text doubled 40 times costs a few
  /// hundred units. With both, all a run makes together is bounded by its
  /// fuel, and so is what it holds (docs/run-limits.md §3): set `fuel` too.
  ///
  /// Only shards known to count what they allocate run under it (those `#( )`
  /// may use, and `COUNTED`). An instance that reaches any other fails with
  /// `uncounted-shard` instead of running;
  /// [`Analysis::uncounted_shard`](crate::signature::Analysis::uncounted_shard)
  /// names that shard beforehand.
  pub fn limit_values(mut self, bytes: usize) -> RunBudget {
    self.meter.limits.value_bytes = bytes;
    self.meter.sizes = true;
    self
  }

  /// Has every instruction that counts done in full, where the VM's loop
  /// counts the simple cases by itself: the reference that is tested against,
  /// which spends the same. Not a stable API.
  #[doc(hidden)]
  pub fn count_in_full(mut self) -> RunBudget {
    self.meter.in_full = true;
    self
  }

  /// Whether values are limited.
  pub(crate) fn limits_values(&self) -> bool {
    self.meter.sizes
  }

  /// A shard or instruction `wire` reaches that is not known to count what it
  /// allocates, looked for with `look` once for each revision of the mesh.
  pub(crate) fn uncounted(
    &self,
    wire: &std::sync::Arc<crate::CompiledWire>,
    revision: u64,
    look: impl FnOnce() -> Option<&'static str>,
  ) -> Option<&'static str> {
    let same = |(w, r): &(_, u64)| std::sync::Arc::ptr_eq(w, wire) && *r == revision;
    if self.counted.borrow().iter().any(same) {
      return None;
    }
    let found = look();
    if found.is_none() {
      self.counted.borrow_mut().push((wire.clone(), revision));
    }
    found
  }
}

struct Interrupt {
  cancel: Option<crate::CancelToken>,
  deadline: Option<Instant>,
}

/// The budgets of one compose-time evaluation. Host-configurable
/// (`Mesh::set_eval_limits`); the defaults are small enough for the device,
/// which composes on device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EvalLimits {
  /// Engine dispatches and VM instructions, plus the work native shards
  /// charge (see the module documentation).
  pub fuel: u64,
  /// Nested function calls, like the mesh's `max_call_depth` at run time.
  pub depth: usize,
  /// The largest value an evaluation may allocate (by the bytes
  /// allocated) or traverse (by its size as text, [`text_size`]).
  pub value_bytes: usize,
  /// The largest result, by its size as text.
  pub output_bytes: usize,
}

impl Default for EvalLimits {
  fn default() -> EvalLimits {
    if cfg!(target_os = "espidf") {
      // An allocation costs a unit per byte, so the fuel also bounds the
      // heap an evaluation can take. The classic ESP32's heap low-water
      // over the acceptance suites is 9.7 KB (CI at f7d3b25, 2026-10-09,
      // set by the frontend suite's deep function chain), so an
      // evaluation keeps below 8 KB.
      EvalLimits {
        fuel: 8_000,
        depth: 32,
        value_bytes: 4 * 1024,
        output_bytes: 2 * 1024,
      }
    } else {
      EvalLimits {
        fuel: 10_000_000,
        depth: 256,
        value_bytes: 1024 * 1024,
        output_bytes: 64 * 1024,
      }
    }
  }
}

/// What one evaluation used, recorded with its cached result: a cache hit
/// is accepted only by a compose context whose limits cover it, so a host
/// with smaller limits never accepts a result it could not have computed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct EvalUsage {
  pub fuel: u64,
  pub depth: usize,
  pub value_bytes: usize,
  pub output_bytes: usize,
}

impl EvalUsage {
  pub fn fits(&self, limits: &EvalLimits) -> bool {
    self.fuel <= limits.fuel
      && self.depth <= limits.depth
      && self.value_bytes <= limits.value_bytes
      && self.output_bytes <= limits.output_bytes
  }
}

/// Bytes a shard reads through per unit of fuel (comparing, printing).
pub const TRAVERSAL_BYTES: usize = 16;

/// How deeply a value built during an evaluation may nest: what reads,
/// prints or drops a value recurses once per level, so a loop that wraps a
/// value in itself must stop long before the stack does.
pub const VALUE_DEPTH: usize = 64;

/// The meter of one running evaluation. Shards reach it through
/// [`crate::instance::LeafCtx::meter`], which is `None` at run time.
pub struct Meter {
  limits: EvalLimits,
  fuel: Cell<u64>,
  depth: Cell<usize>,
  largest: Cell<usize>,
  /// A run-time budget's cancellation flag and deadline.
  interrupt: Option<Interrupt>,
  /// Whether values are limited and charged by size: always in an
  /// evaluation, in a budgeted run with [`RunBudget::limit_values`].
  sizes: bool,
  /// The VM's loop counts nothing by itself (`RunBudget::count_in_full`).
  in_full: bool,
  /// The most the flat stack took so far, which is paid for; 0 before the
  /// run's first call there.
  stack: Cell<usize>,
  /// The fuel past which `step` takes its slow path: the limit, or a
  /// budgeted run's next interrupt check if that comes first.
  stop: Cell<u64>,
  /// The evaluation runs again to locate its failure: the activation
  /// records `trace` (`Engine::steps::<true>`).
  pub(crate) locating: bool,
  /// The instruction the innermost metered VM run is at (`at`), read when
  /// a run fails.
  pc: Cell<usize>,
  /// Where the failure being propagated passed, innermost first
  /// (`stackless::failure_path`): each frame that fails adds itself as it
  /// completes, and a composite that handles the failure clears it.
  pub(crate) trace: std::cell::RefCell<Vec<crate::stackless::Failed>>,
}

impl Meter {
  pub(crate) fn new(limits: EvalLimits) -> Meter {
    Meter {
      limits,
      fuel: Cell::new(0),
      depth: Cell::new(0),
      largest: Cell::new(0),
      interrupt: None,
      sizes: true,
      in_full: false,
      stack: Cell::new(0),
      stop: Cell::new(limits.fuel),
      locating: false,
      pc: Cell::new(0),
      trace: Default::default(),
    }
  }

  /// A run-time meter for a budgeted mesh, which `interrupt` marks: fuel and
  /// interruption only, until values are limited too.
  pub(crate) fn runtime(budget: &Budget) -> Meter {
    Meter {
      interrupt: Some(Interrupt {
        cancel: budget.cancel.clone(),
        deadline: budget.deadline,
      }),
      sizes: false,
      stop: Cell::new(INTERRUPT_EVERY.min(budget.fuel.unwrap_or(u64::MAX))),
      ..Meter::new(EvalLimits {
        fuel: budget.fuel.unwrap_or(u64::MAX),
        depth: usize::MAX,
        value_bytes: usize::MAX,
        output_bytes: usize::MAX,
      })
    }
  }

  /// Fuel spent so far.
  pub(crate) fn fuel_used(&self) -> u64 {
    self.fuel.get()
  }

  /// A meter for running a failed evaluation again to locate the failure.
  pub(crate) fn locating(limits: EvalLimits) -> Meter {
    Meter {
      locating: true,
      ..Meter::new(limits)
    }
  }

  /// The VM is at instruction `pc` (metered runs only).
  #[inline(always)]
  pub(crate) fn at(&self, pc: usize) {
    self.pc.set(pc);
  }

  /// The instruction the VM was last at.
  pub(crate) fn pc(&self) -> usize {
    self.pc.get()
  }

  pub(crate) fn limits(&self) -> &EvalLimits {
    &self.limits
  }

  /// Whether the VM's loop may count the simple cases by itself: in a run that
  /// limits values. An evaluation also records the largest value.
  pub(crate) fn counts_in_loop(&self) -> bool {
    self.sizes && self.interrupt.is_some() && !self.in_full
  }

  /// Spends `units` of fuel; past the budget, every further charge fails
  /// too, so nothing that catches the error can keep the evaluation going.
  /// As `step`, for more than one unit: a budgeted run that passes its next
  /// check here has it here, and one out of fuel says so as a run does, not
  /// as compose does (Astra, 4e7b450).
  pub fn charge(&self, units: u64) -> Result<()> {
    let used = self.fuel.get().saturating_add(units);
    self.fuel.set(used);
    if used > self.stop.get() {
      return self.stopped(used);
    }
    Ok(())
  }

  /// One engine dispatch or VM instruction of a metered run: a unit of
  /// fuel and, every [`INTERRUPT_EVERY`] units of a budgeted run, its
  /// interrupt check. Only the metered instantiations call it; `charge`,
  /// which shared code inlines, stays as it was.
  /// As cheap as `charge(1)`: one comparison against `stop`, the fuel
  /// limit or, in a budgeted run, the next check if that comes first.
  #[inline(always)]
  pub(crate) fn step(&self) -> Result<()> {
    let used = self.fuel.get().saturating_add(1);
    self.fuel.set(used);
    if used > self.stop.get() {
      return self.stopped(used);
    }
    Ok(())
  }

  /// What a run of the VM may spend before it asks again: the fuel spent
  /// so far, and up to where. The VM counts by itself in between.
  pub(crate) fn portion(&self) -> (u64, u64) {
    (self.fuel.get(), self.stop.get().min(1 << 60))
  }

  /// Whether nothing comes after the portion that ends at `stop`: the limit
  /// ends it. Not asked of `self.stop`, which a charge of many units may
  /// have moved on since (`stopped`).
  pub(crate) fn is_last(&self, stop: u64) -> bool {
    stop >= self.limits.fuel
  }

  /// The end of the next portion, once `used` is spent: at least `least`
  /// more, or up to the limit. Between two portions a budgeted run looks at
  /// its cancellation flag and deadline.
  #[cold]
  pub(crate) fn next_portion(&self, used: u64, least: u64) -> Result<u64> {
    self.fuel.set(used);
    let next = used.saturating_add(INTERRUPT_EVERY.max(least));
    self.stop.set(next.min(self.limits.fuel));
    self.interrupted()?;
    Ok(self.portion().1)
  }

  /// The VM has spent `used` in all.
  pub(crate) fn spent(&self, used: u64) {
    self.fuel.set(used);
  }

  /// The limit is reached before the next unit.
  #[cold]
  pub(crate) fn exhausted(&self) -> Error {
    self.fuel.set(self.limits.fuel.saturating_add(1));
    self.out_of_fuel()
  }

  fn out_of_fuel(&self) -> Error {
    if self.interrupt.is_some() {
      return out_of_fuel(self.limits.fuel);
    }
    budget(format!(
      "the evaluation ran out of fuel (limit {})",
      self.limits.fuel
    ))
  }

  /// Whether this meters a budgeted run, not a compose-time evaluation.
  pub(crate) fn at_run_time(&self) -> bool {
    self.interrupt.is_some()
  }

  /// Whether values are limited and charged by size.
  #[inline]
  pub(crate) fn sizes(&self) -> bool {
    self.sizes
  }

  /// Whether an error is the end of the run this meters, which nothing in it
  /// may catch: a limit reached, its deadline, or its cancellation.
  #[cold]
  #[inline(never)]
  pub(crate) fn ended_by(&self, err: &Error) -> bool {
    match err {
      Error::Cancelled => self.interrupted().is_err(),
      Error::Diagnostic(d) => matches!(
        d.code,
        "out-of-fuel" | "value-limit" | "uncounted-shard" | "expansion-budget"
      ),
      _ => false,
    }
  }

  fn interrupted(&self) -> Result<()> {
    if let Some(interrupt) = &self.interrupt
      && (interrupt.cancel.as_ref().is_some_and(|c| c.is_cancelled())
        || interrupt.deadline.is_some_and(|d| Instant::now() >= d))
    {
      return Err(Error::Cancelled);
    }
    Ok(())
  }

  /// Past `stop`: out of fuel, or a budgeted run's check: cancelled, or
  /// past its deadline.
  #[cold]
  #[inline(never)]
  fn stopped(&self, used: u64) -> Result<()> {
    if used > self.limits.fuel {
      return Err(self.out_of_fuel());
    }
    self
      .stop
      .set(used.saturating_add(INTERRUPT_EVERY).min(self.limits.fuel));
    self.interrupted()
  }

  /// `bytes` are about to be allocated for a value: they must be within the
  /// value limit, and the allocation is charged a unit per byte.
  pub fn allocate(&self, bytes: usize) -> Result<()> {
    // A run-time budget without a value limit counts work, not values:
    // nothing is walked or charged by size.
    if !self.sizes {
      return Ok(());
    }
    self.admit(bytes)?;
    self.charge(bytes as u64)
  }

  /// A value grows to `bytes` in place (amortized, nothing copied): only
  /// the value limit applies. The caller charges the work it does.
  pub fn admit(&self, bytes: usize) -> Result<()> {
    if !self.sizes {
      return Ok(());
    }
    if bytes > self.limits.value_bytes {
      return Err(self.too_large(format!(
        "a value would grow past the value limit of {} bytes",
        self.limits.value_bytes
      )));
    }
    self.largest.set(self.largest.get().max(bytes));
    Ok(())
  }

  /// A value grows by `added` bytes to `whole`: in place, or, when something
  /// else holds it (`shared`), in a copy of all of it. Without a value limit
  /// only what is added counts either way, so that what a program spends does
  /// not depend on who else holds its values.
  pub fn grow(&self, whole: usize, added: usize, shared: bool) -> Result<()> {
    if shared && self.sizes {
      return self.allocate(whole);
    }
    self.admit(whole)?;
    self.charge(added as u64)
  }

  /// A value a shard is about to read through (compare, print): measured
  /// with an early exit, it must be within the value limit, and the read is
  /// charged by its size. Returns the size.
  pub fn traverse(&self, value: &Var) -> Result<usize> {
    if !self.sizes {
      return Ok(0);
    }
    let cap = self.most_to_read(TRAVERSAL_BYTES);
    let Some(bytes) = text_size(value, cap) else {
      return Err(self.read_past(cap, TRAVERSAL_BYTES));
    };
    self.charge((bytes / TRAVERSAL_BYTES + 1) as u64)?;
    Ok(bytes)
  }

  /// How many bytes of a value may be looked at, at a unit for `each`: up to
  /// the value limit, and no more than the fuel left pays for.
  pub(crate) fn most_to_read(&self, each: usize) -> usize {
    let left = self.limits.fuel.saturating_sub(self.fuel.get());
    let paid = usize::try_from(left).unwrap_or(usize::MAX);
    self.limits.value_bytes.min(paid.saturating_mul(each))
  }

  /// A value was more than `cap`, which `most_to_read` gave.
  #[cold]
  pub(crate) fn read_past(&self, cap: usize, each: usize) -> Error {
    if cap < self.limits.value_bytes {
      let units = (cap / each) as u64;
      if let Err(err) = self.charge(units.saturating_add(1)) {
        return err;
      }
    }
    self.too_large(format!(
      "a value to compare or print is larger than the value limit of {} bytes",
      self.limits.value_bytes
    ))
  }

  /// A value nests too many levels (`nest`).
  #[cold]
  pub(crate) fn too_deep(&self) -> Error {
    self.too_large(format!(
      "a value would nest deeper than {VALUE_DEPTH} levels"
    ))
  }

  /// `value` is about to become an element of a new or grown sequence or
  /// table: it must nest less than [`VALUE_DEPTH`] levels. Measured with an
  /// early exit at that depth, and charged a unit per element read.
  pub fn nest(&self, value: &Var) -> Result<()> {
    if !self.sizes {
      return Ok(());
    }
    // A widely shared value can hold far more elements than memory: the
    // walk stops when it has read as many as the fuel left pays for.
    let left = self.limits.fuel.saturating_sub(self.fuel.get());
    let mut nodes = 0u64;
    let mut walk = Walk::new(value);
    while let Some((v, level)) = walk.next() {
      nodes += 1;
      if nodes > left {
        return self.charge(nodes);
      }
      if level >= VALUE_DEPTH {
        self.charge(nodes)?;
        return Err(self.too_deep());
      }
      walk.enter(v);
    }
    self.charge(nodes)
  }

  /// Bytes read through: a table's key, which is hashed or compared.
  pub fn read(&self, bytes: usize) -> Result<()> {
    if !self.sizes || bytes < TRAVERSAL_BYTES {
      return Ok(());
    }
    self.charge((bytes / TRAVERSAL_BYTES) as u64)
  }

  /// `read`, of a value that is a key if it is a text.
  pub(crate) fn key(&self, key: &Var) -> Result<()> {
    self.read(key.as_str().map_or(0, str::len))
  }

  /// A frame of `bytes` was built for a call site or a passed block, which
  /// keeps it for its next entry. It is charged as an allocation; it is no
  /// value, so the value limit does not apply.
  pub(crate) fn frame(&self, bytes: usize) -> Result<()> {
    if !self.sizes {
      return Ok(());
    }
    self.charge(bytes as u64)
  }

  /// The run starts on a flat stack of `bytes`, the same for every run.
  pub(crate) fn starts_flat_stack(&self, bytes: usize) {
    self.stack.set(bytes);
  }

  /// The flat stack is about to take `bytes`: paid for as far as it did not
  /// take as much before.
  pub(crate) fn flat_stack(&self, bytes: usize) -> Result<()> {
    let paid = self.stack.get();
    if !self.sizes || bytes <= paid {
      return Ok(());
    }
    self.charge((bytes - paid) as u64)?;
    self.stack.set(bytes);
    Ok(())
  }

  /// Whether the run has used the flat stack.
  pub(crate) fn used_flat_stack(&self) -> bool {
    self.stack.get() > 0
  }

  /// What a call of a body with `slots` to release costs beyond the
  /// instruction: a unit for 16, so none for an ordinary body.
  pub(crate) fn releases(&self, slots: usize) -> u64 {
    if self.sizes { slots as u64 / 16 } else { 0 }
  }

  /// A value over a limit: an activation error in a run, a compose error in
  /// an evaluation.
  #[cold]
  fn too_large(&self, message: String) -> Error {
    if self.interrupt.is_none() {
      return budget(message);
    }
    stop("value-limit", message)
  }

  /// Records a call depth reached.
  pub(crate) fn note_depth(&self, depth: usize) {
    self.depth.set(self.depth.get().max(depth));
  }

  pub(crate) fn usage(&self, output_bytes: usize) -> EvalUsage {
    EvalUsage {
      fuel: self.fuel.get(),
      depth: self.depth.get(),
      value_bytes: self.largest.get(),
      output_bytes,
    }
  }
}

/// A run-time budget's fuel spent: an `out-of-fuel` activation diagnostic.
#[cold]
fn out_of_fuel(fuel: u64) -> Error {
  stop(
    "out-of-fuel",
    format!("the run ran out of fuel (budget {fuel})"),
  )
}

/// An instance that may not run under a value limit, since it reaches `shard`.
#[cold]
pub(crate) fn uncounted(shard: &str) -> Error {
  let why = match shard {
    "Maybe" => "it logs the error it catches, unless `silent: true`",
    _ => "it is not known to count what it allocates",
  };
  stop(
    "uncounted-shard",
    format!("{shard} may not run under a value limit: {why}"),
  )
}

/// A limit of a budgeted run, by its code ([`ends_run`]).
#[cold]
fn stop(code: &'static str, message: String) -> Error {
  Error::Diagnostic(Box::new(Diagnostic::new(
    Phase::Activate,
    "activation-error",
    code,
    message,
  )))
}

/// An `expansion-budget` diagnostic (located by the caller at the `#( )`).
#[cold]
pub(crate) fn budget(message: String) -> Error {
  Error::Diagnostic(Box::new(Diagnostic::new(
    Phase::Compose,
    "compose-error",
    "expansion-budget",
    message,
  )))
}

/// A value's size as text (an upper bound of [`Var::text`]'s length, which
/// prints strings as they are), or `None` past `cap`. Iterative, and it
/// stops as soon as the size passes `cap`, so a deeply nested or widely
/// shared value costs at most `cap` steps to measure.
pub fn text_size(value: &Var, cap: usize) -> Option<usize> {
  let mut size = 0usize;
  let mut walk = Walk::new(value);
  while let Some((v, _)) = walk.next() {
    size += match v {
      Var::Seq(items) => 2 + items.len(),
      Var::Table(table) => {
        let mut keys = 2;
        for k in table.keys() {
          keys += k.len() + 3;
          if size + keys > cap {
            return None;
          }
        }
        keys
      }
      v => flat_size(v).expect("nothing in it"),
    };
    if size > cap {
      return None;
    }
    walk.enter(v);
  }
  Some(size)
}

/// `text_size` of a value that holds no others; `None` of a sequence or a
/// table.
#[inline]
pub(crate) fn flat_size(value: &Var) -> Option<usize> {
  Some(match value {
    Var::None | Var::Bool(_) => 5,
    Var::Int(_) => 20,
    // The longest shortest form of an f64, exponent included.
    Var::Float(_) => 32,
    Var::Float2(_) => 8 + 2 * 33,
    Var::Float3(_) => 8 + 3 * 33,
    Var::Float4(_) => 8 + 4 * 33,
    Var::String(s) => s.len(),
    // `@bytes(`, two digits a byte, `)`.
    Var::Bytes(b) => 8 + 2 * b.len(),
    // `Type.Name#id`, a 20-digit id at most.
    Var::Object(o) => o.object_type().name.len() + 21,
    Var::Seq(_) | Var::Table(_) => return None,
  })
}

/// How long [`Var::text`] is, exactly; `None` when it is more than `cap`. A
/// value is walked for it as far as one of `cap` bytes may have parts: each
/// takes at most 32 bytes in `text_size`'s reckoning for one that it is.
pub fn text_length(value: &Var, cap: usize) -> Option<usize> {
  text_size(value, cap.saturating_mul(32))?;
  let mut length = 0usize;
  let mut one = String::new();
  let mut walk = Walk::new(value);
  while let Some((v, _)) = walk.next() {
    // Brackets, and what is between two elements.
    let around = |parts: usize| 2 + parts.saturating_sub(1);
    length += match v {
      Var::String(text) => text.len(),
      Var::Bytes(bytes) => "@bytes()".len() + 2 * bytes.len(),
      Var::Seq(items) => around(items.len()),
      Var::Table(table) => {
        let keys = table.keys().map(|key| key.len() + ": ".len());
        around(table.len()) + keys.sum::<usize>()
      }
      other => {
        one.clear();
        crate::var::write_text(other, &mut one);
        one.len()
      }
    };
    if length > cap {
      return None;
    }
    walk.enter(v);
  }
  Some(length)
}

/// A depth-first walk over a value that keeps one iterator per level open,
/// so its memory grows with the nesting, not with the number of elements
/// waiting to be read.
struct Walk<'a> {
  next: Option<&'a Var>,
  open: Vec<Children<'a>>,
}

enum Children<'a> {
  Seq(std::slice::Iter<'a, Var>),
  Table(crate::var::Iter<'a>),
}

impl<'a> Walk<'a> {
  fn new(value: &'a Var) -> Walk<'a> {
    Walk {
      next: Some(value),
      open: Vec::new(),
    }
  }

  /// The next value and its level (the root's is 1).
  fn next(&mut self) -> Option<(&'a Var, usize)> {
    loop {
      if let Some(v) = self.next.take() {
        return Some((v, self.open.len() + 1));
      }
      let item = match self.open.last_mut()? {
        Children::Seq(items) => items.next(),
        Children::Table(entries) => entries.next().map(|(_, v)| v),
      };
      match item {
        Some(v) => self.next = Some(v),
        None => {
          self.open.pop();
        }
      }
    }
  }

  /// Visits the elements of `value`, the value just returned, next.
  fn enter(&mut self, value: &'a Var) {
    match value {
      Var::Seq(items) => self.open.push(Children::Seq(items.iter())),
      Var::Table(table) => self.open.push(Children::Table(table.iter())),
      _ => {}
    }
  }
}

/// The native shards a compose-time evaluation may reach, with the version
/// each was audited at: their work is constant, or charged to the meter in
/// proportion (per byte allocated or traversed), and they check the value
/// limit before allocating. A shard type is eligible only by identity and
/// at the listed version, so a new version is excluded until it is audited
/// again; host shards are never eligible. Shards with effects or persistent
/// state are absent (`Keep`, `Once`, `Log`, `Maybe`, which logs what it
/// catches, `Msg`, `Time.Now`, `Time.Epoch`, `Pause`, `Spawn`), as are
/// `Stop` and `Return`, which have no value to give. Not audited yet: the
/// text-tool shards in `text.rs` before `String.CodePoints`, and `Remove`
/// (a composite through the public interface).
static SAFE: &[(&ShardType, u32)] = {
  use crate::shards::{checks, data, math, seqs, text, values, *};
  &[
    // Constant work.
    (&CONST, 1),
    (&VAR, 1),
    (&BIND, 1),
    (&UPDATE, 2),
    (&GET, 1),
    (&INC, 1),
    (&ADD, 1),
    (&math::SUBTRACT, 1),
    (&math::MULTIPLY, 1),
    (&math::DIVIDE, 1),
    (&math::DEC, 1),
    (&math::ABS, 1),
    (&math::ROUND, 1),
    (&math::FLOOR, 1),
    (&math::CEIL, 1),
    (&math::LENGTH, 1),
    (&math::MOD, 1),
    (&math::MAX, 1),
    (&math::MIN, 1),
    (&IS_LESS, 1),
    (&IS_MORE_EQUAL, 1),
    (&values::IS_MORE, 1),
    (&values::IS_LESS_EQUAL, 1),
    (&values::NOT, 1),
    (&values::IS_NONE, 1),
    (&values::IS_NOT_NONE, 1),
    (&values::TO_FLOAT2, 1),
    (&values::TO_FLOAT3, 1),
    (&values::TO_FLOAT4, 1),
    (&data::TAKE, 1),
    (&data::TAKE_PATH, 1),
    (&data::SEQ_PATTERN, 1),
    (&checks::IS_TRUE, 1),
    (&checks::IS_FALSE, 1),
    (&checks::PASS, 1),
    (&checks::TO_ANY, 1),
    (&checks::TO_ANY_TABLE, 1),
    (&seqs::CLEAR, 1),
    // Composites: the engine and the VM charge their dispatches; `Match`
    // charges each case it compares by size.
    (&WHEN, 1),
    (&WHEN_NOT, 1),
    (&IF, 1),
    (&COND, 1),
    (&MATCH, 1),
    (&ALL, 1),
    (&ANY, 1),
    (&SUB, 1),
    (&REPEAT, 1),
    (&WHILE, 1),
    (&FOR_EACH, 1),
    (&MAP, 1),
    (&FILTER, 1),
    (&REDUCE, 1),
    // Runs the block its call passed, which composes (and is checked)
    // at the call site like any other code there.
    (&RUN, 1),
    (&CALL, 1),
    // Charged by size: allocation, traversal, or a string's bytes.
    (&data::PUSH, 1),
    (&data::SEQ_MAKE, 1),
    (&data::TABLE_MAKE, 1),
    (&data::STRING_FORMAT, 1),
    (&values::IS, 1),
    (&values::IS_NOT, 1),
    (&values::IS_ANY, 1),
    (&values::COUNT, 1),
    (&values::TO_STRING, 1),
    (&values::TO_INT, 1),
    (&values::TO_FLOAT, 1),
    (&values::TO_HEX, 1),
    (&values::BYTES_TO_STRING, 1),
    (&values::STRING_TO_BYTES, 1),
    (&values::PARSE_INT, 1),
    (&values::PARSE_FLOAT, 1),
    (&values::EXPECT_INT, 1),
    (&values::EXPECT_FLOAT, 1),
    (&values::EXPECT_BOOL, 1),
    (&values::EXPECT_STRING, 1),
    (&values::EXPECT_SEQ, 1),
    (&values::EXPECT_TABLE, 1),
    (&values::EXPECT_FLOAT2, 1),
    (&values::EXPECT_FLOAT3, 1),
    (&values::EXPECT_FLOAT4, 1),
    (&checks::EXPECT_INT_SEQ, 1),
    (&checks::EXPECT_FLOAT_SEQ, 1),
    (&checks::EXPECT_BOOL_SEQ, 1),
    (&checks::EXPECT_STRING_SEQ, 1),
    (&checks::EXPECT_BYTES_SEQ, 1),
    (&checks::EXPECT_TABLE_SEQ, 1),
    (&checks::EXPECT_FLOAT2_SEQ, 1),
    (&checks::EXPECT_FLOAT3_SEQ, 1),
    (&checks::EXPECT_FLOAT4_SEQ, 1),
    (&checks::ASSERT_IS, 1),
    (&checks::ASSERT_IS_NOT, 1),
    (&text::STRING_BYTE_LENGTH, 1),
    (&text::STRING_CODE_POINTS, 1),
    (&text::STRING_FROM_CODE_POINTS, 1),
    (&text::STRING_CLEAN_UTF8, 1),
    (&text::HEX_TO_BYTES, 1),
    (&text::BYTES_TO_INTS, 1),
    (&text::INTS_TO_BYTES, 1),
    (&text::STRING_PAD_START, 1),
    (&text::STRING_PAD_END, 1),
    (&seqs::APPEND_TO, 1),
    (&seqs::PREPEND_TO, 1),
    (&seqs::EXTEND, 1),
    (&seqs::POP_FRONT, 1),
    (&seqs::DROP_FRONT, 1),
    (&seqs::REVERSE, 1),
    (&seqs::INDEX_OF, 1),
    (&seqs::FIRST, 1),
    (&seqs::LAST, 1),
  ]
};

/// Whether a compose-time evaluation may run this shard type. Asked for
/// every node compose builds, so the list is searched by address.
pub fn eligible(ty: &ShardType) -> bool {
  if crate::SMALL {
    // The list would stay for good.
    let mut safe = SAFE.iter();
    return safe.any(|(t, version)| std::ptr::eq(*t, ty) && *version == ty.desc.version);
  }
  static SORTED: std::sync::OnceLock<Vec<(usize, u32)>> = std::sync::OnceLock::new();
  let sorted = SORTED.get_or_init(|| {
    let mut sorted: Vec<(usize, u32)> = SAFE
      .iter()
      .map(|(ty, version)| (std::ptr::from_ref(*ty) as usize, *version))
      .collect();
    sorted.sort_unstable();
    sorted
  });
  let address = std::ptr::from_ref(ty) as usize;
  sorted
    .binary_search_by_key(&address, |(a, _)| *a)
    .is_ok_and(|i| sorted[i].1 == ty.desc.version)
}

/// The shards a run under a value limit may reach beyond [`SAFE`], audited in
/// the same way: `#( )` leaves them out for another reason (they have no
/// value to give, keep state, wait, or read the clock), or did not have them
/// before they counted.
///
/// Not here, so refused: `Log` and `Msg` (the host's log grows), `Spawn` and
/// what goes with it, `Remove`, the dates, and every shard of another crate.
/// `Maybe` is refused unless it is `silent`, for its log (`does_not_count`).
static COUNTED: &[(&ShardType, u32)] = {
  use crate::shards::{text, values, *};
  &[
    // Constant work.
    (&KEEP, 1),
    (&ONCE, 1),
    // The messages of failures are of a fixed size, but for `Fail`'s, which
    // it charges; making one a value is charged.
    (&MAYBE, 1),
    (&RETURN, 1),
    (&PAUSE, 1),
    (&values::STOP, 1),
    (&values::TIME_NOW, 1),
    (&values::TIME_EPOCH, 1),
    (&values::TIME_EPOCH_MS, 1),
    (&text::TO_LEB128, 1),
    (&text::FROM_LEB128, 1),
    (&text::FAIL, 1),
    // Charged by size.
    (&text::STRING_JOIN, 1),
    (&text::STRING_SPLIT, 1),
    (&text::STRING_REPLACE, 1),
    (&text::STRING_CONTAINS, 1),
    (&text::STRING_STARTS, 1),
    (&text::STRING_ENDS, 1),
    (&text::STRING_TRIM, 1),
    (&text::STRING_TO_UPPER, 1),
    (&text::STRING_TO_LOWER, 1),
    (&text::STRING_ENCODE_URI, 1),
    (&text::STRING_DECODE_URI, 1),
    (&text::SLICE, 1),
    (&text::BYTES_JOIN, 1),
    (&text::TO_BASE64, 1),
    (&text::FROM_BASE64, 1),
    (&text::TO_JSON, 1),
    (&text::FROM_JSON, 1),
    (&text::IS_INT, 1),
    (&text::IS_FLOAT, 1),
    (&text::IS_BOOL, 1),
    (&text::IS_STRING, 1),
    (&text::IS_BYTES, 1),
    (&text::IS_SEQ, 1),
    (&text::IS_TABLE, 1),
    (&text::SORT, 1),
  ]
};

/// Whether a shard type that is not [`eligible`] may run under a value limit.
pub(crate) fn counted_at_run_time(ty: &ShardType) -> bool {
  let mut counted = COUNTED.iter();
  counted.any(|(t, version)| std::ptr::eq(*t, ty) && *version == ty.desc.version)
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::sync::Arc;

  #[test]
  fn text_size_bounds_text_and_stops_at_the_cap() {
    let values = [
      Var::None,
      Var::Bool(false),
      Var::Int(i64::MIN),
      Var::Float(-1.7976931348623157e308),
      Var::Float(1.2345678901234567e-300),
      Var::Float(f64::NAN),
      Var::float4(f32::MIN, f32::MIN_POSITIVE, -0.0, 1.0e-45),
      Var::string("héllo"),
      Var::from_seq(Arc::new(vec![Var::Int(1), Var::string("a b")])),
      Var::table([("key", Var::Float(0.1)), ("k", Var::None)]),
    ];
    for v in &values {
      let size = text_size(v, usize::MAX).unwrap();
      assert!(v.text().len() <= size, "{v}: {} > {size}", v.text().len());
    }
    // A widely shared value: 2^40 elements as text, measured in a few steps.
    let mut shared = Var::Int(1);
    for _ in 0..40 {
      shared = Var::from_seq(Arc::new(vec![shared.clone(), shared]));
    }
    assert_eq!(text_size(&shared, 1000), None);
  }

  /// Many units at once, past the next check of a budgeted run and past its
  /// limit: the check happens, and running out is the run's, not compose's
  /// (Astra, 4e7b450).
  #[test]
  fn a_bulk_charge_is_checked_like_single_units() {
    let cancel = crate::CancelToken::default();
    let budget = Budget {
      fuel: Some(20_000),
      cancel: Some(cancel.clone()),
      ..Default::default()
    };
    let meter = Meter::runtime(&budget);
    meter.charge(10_000).expect("within the budget");
    let Err(Error::Diagnostic(d)) = meter.charge(10_001) else {
      panic!("past the budget");
    };
    assert_eq!((d.code, d.phase), ("out-of-fuel", Phase::Activate));
    let meter = Meter::runtime(&budget);
    cancel.cancel();
    assert!(matches!(meter.charge(10_000), Err(Error::Cancelled)));
    // The same through the VM's portions.
    let meter = Meter::runtime(&budget);
    assert!(matches!(meter.next_portion(4096, 1), Err(Error::Cancelled)));
    let evaluation = Meter::new(EvalLimits {
      fuel: 10,
      ..EvalLimits::default()
    });
    let Err(Error::Diagnostic(d)) = evaluation.charge(11) else {
      panic!("past the limit");
    };
    assert_eq!(d.code, "expansion-budget");
  }

  /// The limits of an evaluation end it as those of a run do: by the codes both
  /// have. (Nothing in one can catch an error today: `Maybe` is not on `SAFE`,
  /// and a host's composite never is.)
  #[test]
  fn an_evaluation_is_ended_by_its_limits() {
    let evaluation = Meter::new(EvalLimits {
      fuel: 1000,
      value_bytes: 100,
      ..EvalLimits::default()
    });
    let mut deep = Var::None;
    for _ in 0..VALUE_DEPTH {
      deep = Var::seq(vec![deep]);
    }
    for ended in [
      evaluation.allocate(101),
      evaluation.nest(&deep),
      evaluation.charge(1001),
    ] {
      assert!(evaluation.ended_by(&ended.expect_err("over the limit")));
    }
    assert!(!evaluation.ended_by(&Error::Activation("no".into())));
    assert!(!eligible(&crate::shards::MAYBE));
  }

  /// What is measured is what is written, to the byte, and nothing is cut off
  /// one byte early or late.
  #[test]
  fn lengths_are_those_of_what_is_written() {
    let scalars = [
      Var::None,
      Var::Bool(true),
      Var::Bool(false),
      Var::Int(i64::MIN),
      Var::Int(7),
      Var::Float(0.1),
      Var::Float(-2.0),
      Var::Float(1e300),
      Var::Float(5e-324),
      Var::float2(0.1, 2.0),
      Var::float3(1.0, 2.5, 1.0e-45),
      Var::float4(f32::MIN, 0.0, -0.0, 3.0),
      Var::string(""),
      Var::string("a\"b\\c\n\r\t\u{0}\u{1f}\u{7f}é日\u{10ffff}"),
    ];
    let mut values = scalars.to_vec();
    values.push(Var::seq(vec![]));
    values.push(Var::seq(scalars.to_vec()));
    values.push(Var::table(Vec::<(&str, Var)>::new()));
    values.push(Var::table([
      ("k \n\u{1}é", Var::seq(scalars.to_vec())),
      ("", Var::Int(1)),
    ]));
    values.push(Var::seq(vec![Var::seq(vec![values[17].clone()]); 3]));
    let without_json = [Var::Float(f64::NAN), Var::bytes(b"\x00\xff")];
    for value in values.iter().chain(&without_json) {
      let text = value.text();
      assert_eq!(text_length(value, text.len()), Some(text.len()), "{text}");
      if !text.is_empty() {
        assert_eq!(text_length(value, text.len() - 1), None, "{text}");
      }
      for indent in [0, 1, 3] {
        let written = match indent {
          0 => crate::json::write(value),
          indent => crate::json::write_pretty(value, indent),
        };
        let Ok(written) = written else {
          assert!(crate::json::length(value, indent, usize::MAX).is_err());
          continue;
        };
        let length = |cap| crate::json::length(value, indent, cap);
        assert_eq!(length(written.len()), Ok(Some(written.len())), "{written}");
        assert_eq!(length(written.len() - 1), Ok(None), "{written}");
      }
    }
  }

  #[test]
  fn walks_hold_one_iterator_per_level() {
    // Three levels of 1000 elements: a walk that queued the waiting
    // elements would hold thousands at once.
    let row = Var::from_seq(Arc::new(vec![Var::Int(1); 1000]));
    let table = Var::table([("row", row.clone())]);
    let value = Var::from_seq(Arc::new(vec![table; 1000]));
    let mut walk = Walk::new(&value);
    let (mut nodes, mut widest) = (0, 0);
    while let Some((v, level)) = walk.next() {
      nodes += 1;
      widest = widest.max(walk.open.len());
      assert!(level <= 4);
      walk.enter(v);
    }
    assert_eq!(nodes, 1 + 1000 * (2 + 1000));
    assert_eq!(widest, 3);
    // Nesting is measured the same way, and charged a unit per element.
    let meter = Meter::new(EvalLimits {
      fuel: 10_000_000,
      ..EvalLimits::default()
    });
    meter.nest(&value).unwrap();
    assert_eq!(meter.usage(0).fuel, nodes);
  }

  #[test]
  fn the_safe_list_names_catalog_shards_at_their_versions() {
    for (ty, version) in SAFE.iter().chain(COUNTED) {
      assert_eq!(ty.desc.version, *version, "{} was not audited", ty.name());
    }
    for (ty, _) in COUNTED {
      assert!(!eligible(ty) && counted_at_run_time(ty), "{}", ty.name());
    }
    let log = &crate::shards::values::LOG;
    assert!(!eligible(log) && !counted_at_run_time(log));
    assert!(!eligible(&crate::shards::KEEP));
    assert!(!eligible(&crate::shards::values::LOG));
    assert!(eligible(&crate::shards::CONST));
  }
}
