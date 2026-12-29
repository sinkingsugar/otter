//! The flat stack: the slots and the activations of the calls the VM makes
//! without the engine. A mesh keeps one, and lends it to a run for the
//! length of a call (`stackless::flat`).

use super::code::{Ins, MASKED, Site};
use crate::var::{Var, assign};

/// Where a call returns to: the call instruction, and its frame.
#[derive(Clone, Copy)]
pub(crate) struct Activation {
  pub pc: *const Ins,
  pub base: *mut Var,
}

/// Every slot and activation above those in use is spare, and every spare
/// slot holds a value with nothing to release: a call writes its arguments
/// over them without looking.
pub(crate) struct Stack {
  slots: *mut [Var],
  activations: *mut [std::mem::MaybeUninit<Activation>],
  /// How deep the outermost call is, and the deepest one allowed.
  entered_at: usize,
  limit: usize,
  /// Stop at every new depth, for a meter that records it.
  watched: bool,
  /// The deepest activation the run was let use.
  allowed: usize,
}

// SAFETY: the slots and activations are owned; activations are read only
// during a call, on the thread that runs it.
unsafe impl Send for Stack {}

const FIRST_SLOTS: usize = if crate::SMALL { 16 } else { 64 };
const FIRST_ACTIVATIONS: usize = if crate::SMALL { 4 } else { 16 };
/// What stays between calls.
const KEPT_SLOTS: usize = if crate::SMALL { 32 } else { 1 << 13 };
const KEPT_ACTIVATIONS: usize = if crate::SMALL { 8 } else { 1 << 10 };

fn slots(n: usize) -> *mut [Var] {
  let slots: Box<[Var]> = std::iter::repeat_with(|| Var::None).take(n).collect();
  Box::into_raw(slots)
}

fn activations(n: usize) -> *mut [std::mem::MaybeUninit<Activation>] {
  Box::into_raw(Box::new_uninit_slice(n))
}

impl Default for Stack {
  fn default() -> Stack {
    Stack {
      slots: slots(FIRST_SLOTS),
      activations: activations(FIRST_ACTIVATIONS),
      entered_at: 0,
      limit: 0,
      watched: false,
      allowed: 0,
    }
  }
}

impl Drop for Stack {
  fn drop(&mut self) {
    // SAFETY: made by `Box::into_raw`, freed once. A panic loses the stack
    // in the middle of a call, where some slots are only lent what they
    // hold: values are leaked then rather than released twice, so the slots
    // are freed without dropping any.
    unsafe {
      drop(Box::from_raw(
        self.slots as *mut [std::mem::MaybeUninit<Var>],
      ));
      drop(Box::from_raw(self.activations));
    }
  }
}

impl Stack {
  /// An outermost call at `depth` whose body reaches `reach` slots: its
  /// first slot.
  pub(crate) fn start(
    &mut self,
    reach: usize,
    depth: usize,
    limit: usize,
    watched: bool,
  ) -> *mut Var {
    if reach > self.slots.len() {
      let old = std::mem::replace(&mut self.slots, slots(reach.max(2 * FIRST_SLOTS)));
      // SAFETY: made by `Box::into_raw`; nothing runs.
      drop(unsafe { Box::from_raw(old) });
    }
    (self.entered_at, self.limit, self.watched) = (depth, limit, watched);
    self.allowed = 1;
    if !watched {
      self.allow();
    }
    self.slots.cast()
  }

  /// The bytes the stack takes with `slots` and `activations`.
  fn bytes(slots: usize, activations: usize) -> usize {
    slots * size_of::<Var>() + activations * size_of::<Activation>()
  }

  pub(crate) fn size(&self) -> usize {
    Stack::bytes(self.slots.len(), self.activations.len())
  }

  /// What it will take once `start` has made room for `reach` slots.
  pub(crate) fn started(&self, reach: usize) -> usize {
    let slots = match reach > self.slots.len() {
      true => reach.max(2 * FIRST_SLOTS),
      false => self.slots.len(),
    };
    Stack::bytes(slots, self.activations.len())
  }

  /// And once `grow` has.
  ///
  /// # Safety
  /// As `grow`.
  pub(crate) unsafe fn grown(&self, sp: *mut Activation, base: *mut Var, reach: usize) -> usize {
    // SAFETY: the caller's.
    let (used, offset) = unsafe {
      (
        sp.offset_from(self.first()) as usize,
        base.offset_from(self.slots.cast::<Var>()) as usize,
      )
    };
    let activations = match used == self.activations.len() {
      true => 2 * used,
      false => self.activations.len(),
    };
    let slots = match offset + reach > self.slots.len() {
      true => (offset + reach).max(2 * self.slots.len()),
      false => self.slots.len(),
    };
    Stack::bytes(slots, activations)
  }

  /// Lets the run use every activation there is, within the limit: the
  /// outermost takes the first.
  fn allow(&mut self) {
    self.allowed = self
      .activations
      .len()
      .min(self.limit.saturating_sub(self.entered_at).saturating_add(1));
  }

  pub(crate) fn first(&self) -> *mut Activation {
    self.activations.cast()
  }

  /// The end of the activations a run may use.
  pub(crate) fn sp_end(&self) -> *mut Activation {
    // SAFETY: at most the activations' length.
    unsafe { self.first().add(self.allowed) }
  }

  pub(crate) fn end(&self) -> *mut Var {
    // SAFETY: one past the last.
    unsafe { self.slots.cast::<Var>().add(self.slots.len()) }
  }

  pub(crate) fn limit(&self) -> usize {
    self.limit
  }

  /// The call depth of the running body, with activations up to `sp`.
  pub(crate) fn depth(&self, sp: *mut Activation) -> usize {
    // SAFETY: `sp` is inside the activations; the outermost is one.
    self.entered_at + unsafe { sp.offset_from(self.first()) } as usize - 1
  }

  /// Room for one more activation past `sp`, and for `reach` slots from
  /// `base` on; returns both where they are now, or the depth when the
  /// limit is reached.
  ///
  /// # Safety
  /// `sp` and `base` are the running call's.
  pub(crate) unsafe fn grow(
    &mut self,
    sp: *mut Activation,
    base: *mut Var,
    reach: usize,
  ) -> Result<(*mut Activation, *mut Var), usize> {
    // SAFETY: the caller's: `sp` is inside the activations and `base` inside
    // the slots. Both are read again from their offsets after a move, and
    // nothing else points in: the loop's own copies are what is returned.
    unsafe {
      let used = sp.offset_from(self.first()) as usize;
      if self.depth(sp) >= self.limit {
        return Err(self.depth(sp));
      }
      if used == self.activations.len() {
        let new = activations(2 * used);
        std::ptr::copy_nonoverlapping(self.first(), new.cast(), used);
        drop(Box::from_raw(std::mem::replace(&mut self.activations, new)));
      }
      if self.watched {
        self.allowed = self.allowed.max(used + 1);
      } else {
        self.allow();
      }
      let old = self.slots.cast::<Var>();
      let offset = base.offset_from(old) as usize;
      if offset + reach > self.slots.len() {
        let new = slots((offset + reach).max(2 * self.slots.len()));
        // Moved bit for bit, loans too; the old ones are freed without a
        // drop. What is copied over holds nothing to release.
        std::ptr::copy_nonoverlapping(old, new.cast(), self.slots.len());
        let before = std::mem::replace(&mut self.slots, new);
        // The first activation's base is the engine's frame.
        for i in 1..used {
          let base = &mut (*self.first().add(i)).base;
          *base = new.cast::<Var>().add(base.offset_from(old) as usize);
        }
        drop(Box::from_raw(before as *mut [std::mem::MaybeUninit<Var>]));
      }
      Ok((self.first().add(used), self.slots.cast::<Var>().add(offset)))
    }
  }

  /// Ends every call in progress, the one way out of a failure: loans are
  /// given back first, then everything held is released. `site_of` finds a
  /// call's site; `base` and `reach` are the running body's, `pending` the
  /// call whose arguments it was placing, with where they start.
  ///
  /// # Safety
  /// `sp`, `base` and `reach` are the running call's.
  pub(crate) unsafe fn unwind<'a>(
    &mut self,
    sp: *mut Activation,
    base: *mut Var,
    reach: usize,
    pending: Option<(*mut Var, &Site)>,
    site_of: impl Fn(*const Ins) -> &'a Site,
  ) {
    // SAFETY: the caller's: every activation below `sp` is a call in
    // progress, whose arguments start at its callee's base. Loans end first,
    // so what is released after is each value's only owner here.
    unsafe {
      if let Some((arguments, site)) = pending {
        give_back_loans(arguments, site);
      }
      let used = base.add(reach).offset_from(self.slots.cast()) as usize;
      let (mut sp, mut callee) = (sp, base);
      while sp != self.first() {
        sp = sp.sub(1);
        let caller = &*sp;
        give_back_loans(callee, site_of(caller.pc));
        callee = caller.base;
      }
      for i in 0..used.min(self.slots.len()) {
        assign(&mut *self.slots.cast::<Var>().add(i), Var::None);
      }
    }
  }

  /// After a run: what an unusually deep one grew is given back.
  pub(crate) fn trim(&mut self) {
    if self.slots.len() > KEPT_SLOTS {
      let old = std::mem::replace(&mut self.slots, slots(FIRST_SLOTS));
      // SAFETY: made by `Box::into_raw`; no call runs, so nothing is lent.
      drop(unsafe { Box::from_raw(old) });
    }
    if self.activations.len() > KEPT_ACTIVATIONS {
      let old = std::mem::replace(&mut self.activations, activations(FIRST_ACTIVATIONS));
      // SAFETY: as above.
      drop(unsafe { Box::from_raw(old) });
    }
  }
}

/// Unsets the slots of a call's arguments that hold loans, without
/// releasing what they lend.
///
/// # Safety
/// As `end_arguments`.
unsafe fn give_back_loans(slots: *mut Var, site: &Site) {
  let mut lent = site.lent;
  while lent != 0 {
    // SAFETY: a slot of the call's; the value has another owner.
    unsafe { std::ptr::write(slots.add(lent.trailing_zeros() as usize), Var::None) };
    lent &= lent - 1;
  }
}

/// The end of a call's arguments, whose slots start at `slots`.
///
/// # Safety
/// The call placed them as `site` says, and has ended.
pub(crate) unsafe fn end_arguments(slots: *mut Var, site: &Site) {
  // SAFETY: the caller's: the call's first `site.slots` slots.
  unsafe {
    give_back_loans(slots, site);
    let count = site.slots as usize;
    let mut owned = site.owned;
    if count < MASKED {
      owned &= (1 << count) - 1;
    }
    while owned != 0 {
      assign(&mut *slots.add(owned.trailing_zeros() as usize), Var::None);
      owned &= owned - 1;
    }
    for i in MASKED..count {
      assign(&mut *slots.add(i), Var::None);
    }
  }
}
