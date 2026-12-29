//! Values (contract §9, docs/values-and-types.md §2, golden path §7).
//!
//! `Var` is 32 bytes aligned to 16, as 1.x's `SHVar` (what `Float4` needs;
//! alignment 32 measured the same in time and cost a third more in every
//! frame, instruction and step that holds a value, see `bench/values`). The
//! explicit `u8` tag keeps the layout defined (RFC 2195): the tag at offset
//! 0, `Float4` at offset 16, and the table payload after the tag.
//! `tests/values.rs` pins these.

use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::mem::ManuallyDrop;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use crate::object::ObjectRef;
use crate::types::{Shape, Type};

#[derive(Default)]
#[repr(u8, align(16))]
pub enum Var {
  #[default]
  None,
  Bool(bool),
  Int(i64),
  Float(f64),
  Float2(Float2),
  Float3(Float3),
  Float4(Float4),
  /// The variants holding shared storage come last (`is_plain`), and
  /// their storage is released by `Var`'s own drop (see `Drop for Var`):
  /// build them with [`Var::from_string`], [`Var::seq`] and the like.
  String(ManuallyDrop<Arc<str>>),
  Seq(ManuallyDrop<Arc<Vec<Var>>>),
  /// String keys in sorted order (docs/values-and-types.md §2).
  Table(ManuallyDrop<Table>),
  /// Raw bytes (a file read with `@read(... bytes: true)`, binary data).
  Bytes(ManuallyDrop<Arc<[u8]>>),
  /// A host resource ([`crate::object`]): build with [`Var::object`].
  Object(ManuallyDrop<ObjectRef>),
}

/// 1.x's `destroyVar`: a plain value needs nothing, inline; anything else
/// releases its storage out of line (`drop_storage`, its
/// `destroyVarSlow`). Written by hand so a value's drop is this small
/// wherever it happens (the VM, the engine, a sequence freeing its
/// elements), however many variants hold storage: a derived drop grows
/// with every one, and past the compiler's inlining budget every drop of a
/// number became a call (adding `Bytes` made the VM suite 10 to 88 percent
/// slower, 2026-10-09).
impl Drop for Var {
  #[inline(always)]
  fn drop(&mut self) {
    if !self.is_plain() {
      drop_storage(self);
    }
  }
}

#[inline(never)]
fn drop_storage(value: &mut Var) {
  // SAFETY: the storage is dropped once, here, as the value goes away; the
  // payload's own drop is a no-op (`ManuallyDrop`).
  unsafe {
    match value {
      Var::String(s) => ManuallyDrop::drop(s),
      Var::Seq(items) => ManuallyDrop::drop(items),
      Var::Table(table) => ManuallyDrop::drop(table),
      Var::Bytes(bytes) => ManuallyDrop::drop(bytes),
      Var::Object(object) => ManuallyDrop::drop(object),
      _ => {}
    }
  }
}

/// As derived, without the storage wrappers: `Int(1)`, `String("a")`.
impl fmt::Debug for Var {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    match self {
      Var::None => f.write_str("None"),
      Var::Bool(v) => f.debug_tuple("Bool").field(v).finish(),
      Var::Int(v) => f.debug_tuple("Int").field(v).finish(),
      Var::Float(v) => f.debug_tuple("Float").field(v).finish(),
      Var::Float2(v) => f.debug_tuple("Float2").field(v).finish(),
      Var::Float3(v) => f.debug_tuple("Float3").field(v).finish(),
      Var::Float4(v) => f.debug_tuple("Float4").field(v).finish(),
      Var::String(v) => f.debug_tuple("String").field(&&***v).finish(),
      Var::Seq(v) => f.debug_tuple("Seq").field(&***v).finish(),
      Var::Table(v) => f.debug_tuple("Table").field(&**v).finish(),
      Var::Bytes(v) => f.debug_tuple("Bytes").field(&&***v).finish(),
      Var::Object(v) => f.debug_tuple("Object").field(&**v).finish(),
    }
  }
}

/// A plain value is copied bit for bit in place; anything else (a reference
/// count) out of line, explicitly: a derived clone grows with every variant
/// until the compiler stops inlining it, and then every copy of a number
/// is a call (`copy`).
impl Clone for Var {
  #[inline(always)]
  fn clone(&self) -> Var {
    copy(self)
  }
}

/// Two 32-bit floats. Derefs to the array; `Var::Float2(v)` reads `v[0]`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[repr(transparent)]
pub struct Float2(pub [f32; 2]);

/// Three 32-bit floats.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[repr(transparent)]
pub struct Float3(pub [f32; 3]);

/// Four 32-bit floats, aligned for packed arithmetic.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[repr(C, align(16))]
pub struct Float4(pub [f32; 4]);

macro_rules! vector_payload {
  ($name:ident, $n:literal, $variant:ident) => {
    impl Deref for $name {
      type Target = [f32; $n];
      fn deref(&self) -> &[f32; $n] {
        &self.0
      }
    }
    impl DerefMut for $name {
      fn deref_mut(&mut self) -> &mut [f32; $n] {
        &mut self.0
      }
    }
    impl From<[f32; $n]> for $name {
      fn from(c: [f32; $n]) -> $name {
        $name(c)
      }
    }
    impl From<$name> for [f32; $n] {
      fn from(v: $name) -> [f32; $n] {
        v.0
      }
    }
    impl From<[f32; $n]> for Var {
      fn from(c: [f32; $n]) -> Var {
        Var::$variant($name(c))
      }
    }
    impl From<$name> for Var {
      fn from(v: $name) -> Var {
        Var::$variant(v)
      }
    }
  };
}

vector_payload!(Float2, 2, Float2);
vector_payload!(Float3, 3, Float3);
vector_payload!(Float4, 4, Float4);

impl Var {
  pub fn string(s: &str) -> Var {
    Var::from_string(Arc::from(s))
  }

  pub fn bytes(b: &[u8]) -> Var {
    Var::from_bytes(Arc::from(b))
  }

  pub fn from_string(s: Arc<str>) -> Var {
    Var::String(ManuallyDrop::new(s))
  }

  pub fn from_bytes(b: Arc<[u8]>) -> Var {
    Var::Bytes(ManuallyDrop::new(b))
  }

  /// A sequence of these values.
  pub fn seq(items: Vec<Var>) -> Var {
    Var::from_seq(Arc::new(items))
  }

  pub fn from_seq(items: Arc<Vec<Var>>) -> Var {
    Var::Seq(ManuallyDrop::new(items))
  }

  pub fn from_table(table: Table) -> Var {
    Var::Table(ManuallyDrop::new(table))
  }

  /// The sequence's storage, taken out of the value; the value itself when
  /// it is not a sequence.
  pub fn into_seq(self) -> std::result::Result<Arc<Vec<Var>>, Var> {
    match self {
      Var::Seq(_) => {
        let mut this = ManuallyDrop::new(self);
        let Var::Seq(items) = &mut *this else {
          unreachable!()
        };
        // SAFETY: `this` is never dropped, so the storage is taken once.
        Ok(unsafe { ManuallyDrop::take(items) })
      }
      other => Err(other),
    }
  }

  /// The table, taken out of the value; the value itself when it is not a
  /// table.
  pub fn into_table(self) -> std::result::Result<Table, Var> {
    match self {
      Var::Table(_) => {
        let mut this = ManuallyDrop::new(self);
        let Var::Table(table) = &mut *this else {
          unreachable!()
        };
        // SAFETY: `this` is never dropped, so the table is taken once.
        Ok(unsafe { ManuallyDrop::take(table) })
      }
      other => Err(other),
    }
  }

  pub fn float2(x: f32, y: f32) -> Var {
    Var::Float2(Float2([x, y]))
  }

  pub fn float3(x: f32, y: f32, z: f32) -> Var {
    Var::Float3(Float3([x, y, z]))
  }

  pub fn float4(x: f32, y: f32, z: f32, w: f32) -> Var {
    Var::Float4(Float4([x, y, z, w]))
  }

  /// A table from key/value pairs; a repeated key keeps the last value.
  pub fn table<K: Into<Arc<str>>>(entries: impl IntoIterator<Item = (K, Var)>) -> Var {
    Var::from_table(entries.into_iter().collect())
  }

  /// The table, if this is one.
  pub fn as_table(&self) -> Option<&Table> {
    match self {
      Var::Table(t) => Some(t),
      _ => None,
    }
  }

  /// The elements, if this is a sequence.
  pub fn as_seq(&self) -> Option<&[Var]> {
    match self {
      Var::Seq(items) => Some(items),
      _ => None,
    }
  }

  /// Whether the value holds no shared storage (the variants before
  /// `String`): dropping it frees nothing, and a bitwise copy of it is a
  /// whole, independent value. One compare of the tag.
  #[inline(always)]
  pub(crate) fn is_plain(&self) -> bool {
    matches!(
      self,
      Var::None
        | Var::Bool(_)
        | Var::Int(_)
        | Var::Float(_)
        | Var::Float2(_)
        | Var::Float3(_)
        | Var::Float4(_)
    )
  }

  /// The text, if this is a string.
  pub fn as_str(&self) -> Option<&str> {
    match self {
      Var::String(s) => Some(s),
      _ => None,
    }
  }

  /// The bytes, if this is a byte string.
  pub fn as_bytes(&self) -> Option<&[u8]> {
    match self {
      Var::Bytes(b) => Some(b),
      _ => None,
    }
  }

  /// The value's type. A table is the fixed table of its keys; a sequence
  /// of mixed element types is a sequence of their union. A sequence or
  /// table held in several places is typed once.
  pub fn type_of(&self) -> Type {
    Types::default().of(self)
  }

  /// How many nodes [`Var::hash_prefix`] hashes at most.
  pub const HASHED_NODES: usize = 64;

  /// Hashes the value's first [`Var::HASHED_NODES`] nodes (in order, each
  /// sequence and table with its length): consistent with equality, and
  /// bounded however large the value, or however many times it holds one
  /// shared value.
  pub fn hash_prefix<H: Hasher>(&self, state: &mut H) {
    let mut left = Self::HASHED_NODES;
    self.hash_nodes(state, &mut left);
  }

  fn hash_nodes<H: Hasher>(&self, state: &mut H, left: &mut usize) {
    if *left == 0 {
      return;
    }
    *left -= 1;
    match self {
      Var::Seq(items) => {
        std::mem::discriminant(self).hash(state);
        items.len().hash(state);
        for item in items.iter() {
          if *left == 0 {
            break;
          }
          item.hash_nodes(state, left);
        }
      }
      Var::Table(table) => {
        std::mem::discriminant(self).hash(state);
        table.len().hash(state);
        for (key, value) in table.iter() {
          if *left == 0 {
            break;
          }
          key.hash(state);
          value.hash_nodes(state, left);
        }
      }
      scalar => scalar.hash(state),
    }
  }

  /// Where a sequence's or table's contents are stored, and whether
  /// another value shares that storage; `None` for other values. Lets one
  /// walk over a value visit storage it holds in many places once (see
  /// [`Storage`]).
  pub(crate) fn storage(&self) -> Option<(Storage, bool)> {
    match self {
      Var::Seq(items) => Some((
        Storage(Arc::as_ptr(items) as *const (), None),
        Arc::strong_count(items) > 1,
      )),
      Var::Table(table) => Some(table.storage()),
      _ => None,
    }
  }

  /// Whether the value is or holds (at any depth) an object. Storage held
  /// in several places is visited once. Compose refuses such values as
  /// constants: an object never lands in compose output
  /// (docs/host-requirements.md H1).
  pub fn holds_object(&self) -> bool {
    // Only a collection can hold one without being one: the common literal
    // (a number, a string) answers without setting up the walk.
    match self {
      Var::Object(_) => return true,
      Var::Seq(_) | Var::Table(_) => {}
      _ => return false,
    }
    fn walk(v: &Var, seen: &mut Seen<Storage, ()>) -> bool {
      if let Some((key, true)) = v.storage() {
        if seen.get(&key).is_some() {
          return false;
        }
        seen.insert(key, ());
      }
      match v {
        Var::Object(_) => true,
        Var::Seq(items) => items.iter().any(|item| walk(item, seen)),
        Var::Table(table) => table.iter().any(|(_, value)| walk(value, seen)),
        _ => false,
      }
    }
    walk(self, &mut Seen::default())
  }

  /// The same value with every table (at any depth) in struct
  /// representation, its key shape interned. Compose applies this to
  /// literals, so a fixed-typed value is a struct table at runtime
  /// (golden path §7.3); hosts may apply it to values they build once and
  /// pass many times. Interns a shape per distinct key set, so do not apply
  /// it to values with unbounded key sets. A sequence or table held in
  /// several places is converted once and stays shared, so a value built
  /// from copies of another (a constant read in a constant) costs what it
  /// holds, not what it expands to.
  pub fn into_struct_tables(self) -> Var {
    StructTables::default().convert(&self).unwrap_or(self)
  }
}

/// A sequence's or table's storage, as a key for one walk over a value:
/// its address, and a struct table's shape (its keys are not in the
/// storage). Storage held once is reached once, through its one holder, so
/// walks remember only storage shared elsewhere. The address stays valid
/// because the value walked holds every node for the whole walk.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Storage(*const (), Option<Shape>);

/// What one walk over a value remembers per shared storage, created at the
/// first insert: a walk over a value that shares nothing allocates nothing
/// and seeds no hasher.
pub(crate) struct Seen<K, V>(Option<crate::hash::HashMap<K, V>>);

impl<K, V> Default for Seen<K, V> {
  fn default() -> Self {
    Seen(None)
  }
}

impl<K: Eq + Hash, V> Seen<K, V> {
  pub(crate) fn get(&self, key: &K) -> Option<&V> {
    self.0.as_ref()?.get(key)
  }

  pub(crate) fn insert(&mut self, key: K, value: V) {
    self
      .0
      .get_or_insert_with(Default::default)
      .insert(key, value);
  }
}

/// One `into_struct_tables` conversion: the result for each shared
/// [`Storage`] already converted.
#[derive(Default)]
struct StructTables(Seen<Storage, Option<Var>>);

impl StructTables {
  /// `v` with its tables in struct representation, or `None` when it holds
  /// no map table (so the caller keeps `v`, sharing it).
  fn convert(&mut self, v: &Var) -> Option<Var> {
    let (key, shared) = v.storage()?;
    if shared && let Some(done) = self.0.get(&key) {
      return done.clone();
    }
    let converted = match v {
      Var::Seq(items) => self.each(items).map(|items| Var::from_seq(Arc::new(items))),
      Var::Table(table) => match &table.0 {
        TableRepr::Struct { shape, slots } => self.each(slots).map(|slots| {
          Var::from_table(Table::of(TableRepr::Struct {
            shape: *shape,
            slots: slots.into(),
          }))
        }),
        TableRepr::Map(entries) => {
          let shape = Shape::new(entries.iter().map(|(k, _)| k.clone()));
          let mut values = Vec::with_capacity(entries.list.len());
          values.extend(
            entries
              .iter()
              .map(|(_, v)| self.convert(v).unwrap_or_else(|| v.clone())),
          );
          Some(Var::from_table(Table::with_shape(shape, values)))
        }
      },
      _ => unreachable!("only sequences and tables have storage"),
    };
    if shared {
      self.0.insert(key, converted.clone());
    }
    converted
  }

  /// `items` with each converted, or `None` when none needed it.
  fn each(&mut self, items: &[Var]) -> Option<Vec<Var>> {
    let mut out: Option<Vec<Var>> = None;
    for (i, item) in items.iter().enumerate() {
      let converted = self.convert(item);
      match &mut out {
        Some(out) => out.push(converted.unwrap_or_else(|| item.clone())),
        None => {
          if let Some(converted) = converted {
            let mut head = Vec::with_capacity(items.len());
            head.extend_from_slice(&items[..i]);
            head.push(converted);
            out = Some(head);
          }
        }
      }
    }
    out
  }
}

/// One `type_of`: the type of each shared [`Storage`] already typed.
#[derive(Default)]
struct Types(Seen<Storage, Type>);

impl Types {
  fn of(&mut self, v: &Var) -> Type {
    let (key, shared) = match v.storage() {
      Some(storage) => storage,
      None => return Self::scalar(v),
    };
    if shared && let Some(&ty) = self.0.get(&key) {
      return ty;
    }
    let ty = match v {
      Var::Seq(items) => {
        let mut members: Vec<Type> = Vec::new();
        for item in items.iter() {
          let ty = self.of(item);
          if !members.contains(&ty) {
            members.push(ty);
          }
        }
        if members.is_empty() {
          Type::seq(Type::any())
        } else {
          Type::seq(Type::union(members))
        }
      }
      Var::Table(table) => match &table.0 {
        TableRepr::Struct { shape, slots } => {
          let slots: Vec<Type> = slots.iter().map(|v| self.of(v)).collect();
          Type::fixed_table_of(*shape, slots)
        }
        TableRepr::Map(entries) => {
          let mut types = Vec::with_capacity(entries.list.len());
          types.extend(entries.iter().map(|(k, v)| (k.clone(), self.of(v))));
          Type::fixed_table(types)
        }
      },
      _ => unreachable!("only sequences and tables have storage"),
    };
    if shared {
      self.0.insert(key, ty);
    }
    ty
  }

  fn scalar(v: &Var) -> Type {
    match v {
      Var::None => Type::none(),
      Var::Bool(_) => Type::bool(),
      Var::Int(_) => Type::int(),
      Var::Float(_) => Type::float(),
      Var::Float2(_) => Type::float2(),
      Var::Float3(_) => Type::float3(),
      Var::Float4(_) => Type::float4(),
      Var::String(_) => Type::string(),
      Var::Bytes(_) => Type::bytes(),
      Var::Object(o) => o.object_type().to_type(),
      Var::Seq(_) | Var::Table(_) => unreachable!("sequences and tables have storage"),
    }
  }
}

/// A table: string keys in sorted order, values shared copy-on-write
/// (docs/values-and-types.md §2). Cloning is cheap. Two representations
/// with one behavior (golden path §7.3): a **struct** table holds an
/// interned key [`Shape`] and one slot per key, which is what compose
/// produces for every fixed table type, so a literal-key read is an indexed
/// load; a **map** table holds sorted entries, for open tables and values
/// hosts build with [`TableBuilder`] or `collect`. Equality, hashing,
/// printing, iteration and `type_of` do not depend on the representation.
#[derive(Clone)]
pub struct Table(TableRepr);

#[derive(Clone)]
enum TableRepr {
  Struct { shape: Shape, slots: Arc<[Var]> },
  Map(Arc<Entries>),
}

type Entry = (Arc<str>, Var);

/// A map table's entries. A small table's `list` is sorted by key and
/// searched. A table that grows past `INDEXED` keys gets an [`Index`]: the
/// list stays as the keys came, a hash finds them, and their order is worked
/// out when something asks for it. One read in key order between additions
/// (`by_turns`) stays sorted, or is sorted again, up to `SORTED` keys.
#[derive(Default)]
struct Entries {
  list: Vec<Entry>,
  index: Option<Box<Index>>,
  by_turns: AtomicBool,
}

/// Up to this many keys a table has no index. Measured with 4 to 64: a key is
/// found about as fast either way, and one ordered read of a table of 20 to 48
/// keys costs less than what the index saved while they were added. With 64 a
/// table of 100 keys is made 5 % slower than with 16.
const INDEXED: usize = 48;

/// Moving this many entries to add one costs no more than an index and an
/// order beside it.
const SORTED: usize = 128;

/// And in a copy made to add one, this many.
const COPIED: usize = 1024;

/// The contents of table storage nothing else holds. One load where
/// `Arc::get_mut` takes a lock, for the weak references it allows for:
/// table storage is private to this module, which makes none.
#[inline(always)]
fn sole<T: ?Sized>(storage: &mut Arc<T>) -> Option<&mut T> {
  if Arc::strong_count(storage) != 1 {
    return None;
  }
  // What the last other holder did before it let go is seen from here on.
  std::sync::atomic::fence(std::sync::atomic::Ordering::Acquire);
  // SAFETY: this is the only reference, strong or weak, and it is borrowed
  // for as long as the contents are.
  Some(unsafe { &mut *Arc::as_ptr(storage).cast_mut() })
}

fn sole_or_copied(entries: &mut Arc<Entries>) -> &mut Entries {
  if sole(entries).is_none() {
    *entries = Arc::new((**entries).clone());
  }
  sole(entries).expect("just copied")
}

/// Where each key of a list is: open addressing, over at most three quarters
/// of `slots`, whose length is a power of two.
///
/// The hash is a fast one without a seed, so a program does the same work
/// every time, and keys that collide can be made up on purpose. They gain
/// little: no key may be further than `REACH` steps from where its hash
/// points. One that would be turns the index to a hash with a secret, random
/// seed, once and for good. Neither shows in anything but the time: whatever
/// a program sees of a table is in key order.
///
/// The key order is worked out when something asks for it, for all the keys
/// that came since. Each is sorted in once, whoever asks and however often:
/// a key that comes just after the order was asked for goes into it at once,
/// and a copy of the table is made after its keys were sorted in, so that no
/// copy does it again.
struct Index {
  slots: Box<[Slot]>,
  secret: Option<std::hash::RandomState>,
  /// How many entries, from the first, came in key order; the order starts as
  /// theirs.
  ascending: usize,
  /// The key order of the first entries, as it last was worked out, until
  /// `order` takes it; empty: that of the `ascending` ones.
  before: Mutex<Order>,
  /// Every entry in key order.
  order: OnceLock<Order>,
  /// Whether something asked for `order` since a key was last added.
  asked: AtomicBool,
}

/// Part of a key's hash, and the place of its entry, from 1; 0 is empty.
#[derive(Clone, Copy, Default)]
struct Slot {
  hash: u32,
  entry: u32,
}

const REACH: usize = 64;

/// `Err`: the key is not there, and would go in this slot; or there is none
/// for it in reach.
type Found = std::result::Result<usize, Option<usize>>;

impl Index {
  /// Of a sorted list.
  fn new(list: &[Entry]) -> Index {
    let mut index = Index {
      slots: Box::default(),
      secret: None,
      ascending: list.len(),
      before: Mutex::default(),
      order: OnceLock::new(),
      asked: AtomicBool::new(false),
    };
    index.fill(list, list.len() + 1);
    index
  }

  /// Points at every entry anew, with room for `count`.
  fn fill(&mut self, list: &[Entry], count: usize) {
    let slots = (count * 4 / 3 + 1).next_power_of_two();
    // Places are 32 bits: a table would take 200 GB before they run out.
    assert!(u32::try_from(slots).is_ok(), "a table's keys fit u32");
    count_work(slots);
    loop {
      self.slots = vec![Slot::default(); slots].into();
      let all_in_reach = list.iter().enumerate().all(|(i, (key, _))| {
        let hash = self.hash(key);
        let free = self.probe(hash, |_| false).unwrap_err();
        if let Some(free) = free {
          self.point(free, hash, i);
        }
        free.is_some()
      });
      if all_in_reach {
        return;
      }
      self.secret = Some(std::hash::RandomState::new());
    }
  }

  fn point(&mut self, slot: usize, hash: u32, entry: usize) {
    self.slots[slot] = Slot {
      hash,
      entry: entry as u32 + 1,
    };
  }

  #[inline]
  fn hash(&self, key: &str) -> u32 {
    match &self.secret {
      None => crate::hash::short(key.as_bytes()),
      Some(secret) => std::hash::BuildHasher::hash_one(secret, key) as u32,
    }
  }

  /// The entry with this hash that `is` the one, or the slot for it. Steps
  /// grow by one each, which comes by every slot.
  #[inline]
  fn probe(&self, hash: u32, is: impl Fn(usize) -> bool) -> Found {
    let mask = self.slots.len() - 1;
    let mut at = hash as usize & mask;
    let mut step = 0;
    loop {
      let slot = self.slots[at];
      if slot.entry == 0 {
        return Err(Some(at));
      }
      if slot.hash == hash && is(slot.entry as usize - 1) {
        return Ok(slot.entry as usize - 1);
      }
      step += 1;
      if step == REACH && self.secret.is_none() {
        // No key was let go further than this.
        return Err(None);
      }
      at = (at + step) & mask;
    }
  }

  #[inline]
  fn find(&self, list: &[Entry], key: &str) -> (u32, Found) {
    let hash = self.hash(key);
    (hash, self.probe(hash, |i| *list[i].0 == *key))
  }

  /// The place in key order `index` is at, in the list.
  #[inline]
  fn ordered(&self, list: &[Entry], index: usize) -> usize {
    match self.order(list) {
      None => index,
      Some(order) => order.nth(index).map_or(usize::MAX, |i| i as usize),
    }
  }

  /// The places of the entries in key order; `None` when that is the list's.
  #[inline]
  fn order(&self, list: &[Entry]) -> Option<&Order> {
    let order = self.sorted_in(list)?;
    if !self.asked.load(Relaxed) {
      self.asked.store(true, Relaxed);
    }
    Some(order)
  }

  fn copied(&self, list: &[Entry]) -> Index {
    let order = self.sorted_in(list).map(|order| Order {
      copied: true,
      ..order.clone()
    });
    Index {
      slots: self.slots.clone(),
      secret: self.secret.clone(),
      ascending: self.ascending,
      before: Mutex::default(),
      order: order.map_or_else(OnceLock::new, OnceLock::from),
      asked: AtomicBool::new(false),
    }
  }

  /// `order`, for what is not a program's asking.
  #[inline]
  fn sorted_in(&self, list: &[Entry]) -> Option<&Order> {
    if self.ascending == list.len() {
      return None;
    }
    Some(self.order.get_or_init(|| self.sort_in(list)))
  }

  #[cold]
  fn sort_in(&self, list: &[Entry]) -> Order {
    // Were it lost to a panic, all of it would be sorted again.
    let mut before = self.before.lock().unwrap_or_else(PoisonError::into_inner);
    let mut order = std::mem::take(&mut *before);
    if order.root.len() == 0 {
      count_work(self.ascending);
      order = Order::piece((0..self.ascending as u32).collect());
    }
    let from = order.root.len();
    if (list.len() - from).saturating_mul(MERGED) >= from {
      return order.merged(list, from);
    }
    for i in from..list.len() {
      order.add(list, i);
    }
    order
  }

  /// A key was put at the end of the list.
  fn added(&mut self, list: &[Entry]) {
    let last = list.len() - 1;
    if self.ascending == last && list[last - 1].0 < list[last].0 {
      self.ascending += 1;
    } else if let Some(order) = self.order.get_mut() {
      if std::mem::take(self.asked.get_mut()) {
        order.add(list, last);
      } else if let Some(order) = self.order.take() {
        *self
          .before
          .get_mut()
          .unwrap_or_else(PoisonError::into_inner) = order;
      }
    }
  }
}

/// The places of a table's entries in key order: in one piece when they were
/// sorted together, and a tree that counts what is below each child once keys
/// are added one by one. So adding a key and finding the entry at a place take
/// steps for the logarithm of the size, and reading a table that was filled
/// first takes none.
///
/// Most keys of one table start alike. The tree keeps the eight bytes of each
/// key after `alike`, which all of them start with, so most comparisons read
/// no key.
#[derive(Clone, Default)]
struct Order {
  root: Node,
  alike: usize,
  /// How often `alike` got shorter since the tree was made.
  shortened: u8,
  /// In a copy nothing was added to yet: one key may go into a long piece as
  /// it is, which costs less than the copy did.
  copied: bool,
}

#[derive(Clone)]
enum Node {
  /// In one piece, `heads` is empty.
  Leaf {
    heads: Vec<u64>,
    places: Vec<u32>,
  },
  Inner(Box<Inner>),
}

/// At most `CHILDREN` children, none empty; of each its size, the place and
/// the head of the least key it had when it was made (lesser ones only come to
/// the first child), and itself.
#[derive(Clone)]
struct Inner {
  counts: Vec<u32>,
  heads: Vec<u64>,
  firsts: Vec<u32>,
  children: Vec<Node>,
}

/// The longest leaf of a tree. Short where a test cannot have many keys.
const LEAF: usize = if cfg!(miri) { 8 } else { 256 };
const CHILDREN: usize = if cfg!(miri) { 4 } else { 32 };

/// Keys that came since are merged with the ones before when they are at least
/// one to this many of those, and added one by one when they are fewer. So
/// what is merged is at most this many times what was added.
const MERGED: usize = 32;

/// A key to find the place of: `head` is of what comes after `alike`.
struct Wanted<'a> {
  list: &'a [Entry],
  key: &'a str,
  head: u64,
}

impl Wanted<'_> {
  /// How many of the keys, in order, are less.
  #[inline]
  fn after(&self, heads: &[u64], places: &[u32]) -> usize {
    count_work(heads.len().ilog2() as usize + 1);
    let from = heads.partition_point(|head| *head < self.head);
    if heads.get(from) != Some(&self.head) {
      return from;
    }
    let same = heads[from..].partition_point(|head| *head == self.head);
    let less = |i: &u32| *self.list[*i as usize].0 < *self.key;
    from + places[from..from + same].partition_point(less)
  }
}

/// How many bytes two texts start with that are the same.
#[inline]
fn alike(a: &str, b: &str) -> usize {
  let (a, b) = (a.as_bytes(), b.as_bytes());
  let eights = a.as_chunks::<8>().0.iter().zip(b.as_chunks::<8>().0);
  let same = 8 * eights.take_while(|(a, b)| a == b).count();
  let rest = a[same..].iter().zip(&b[same..]);
  same + rest.take_while(|(a, b)| a == b).count()
}

/// In a list at least this long the ends are looked at first.
const ENDS: usize = 16;

/// [`search`] for a key to be added: it often goes at one of the ends, and
/// what it starts with as both ends do, all between them do too.
fn search_to_add(list: &[Entry], key: &str) -> std::result::Result<usize, usize> {
  let ([(first, _), .., (last, _)], ENDS..) = (list, list.len()) else {
    return search(list, key);
  };
  if **last < *key {
    return Err(list.len());
  }
  if *key < **first {
    return Err(0);
  }
  let alike = alike(first, key).min(alike(last, key));
  let wanted = head(&key.as_bytes()[alike..]);
  halving(list, |(there, _)| {
    let ordering = head(&there.as_bytes()[alike..]).cmp(&wanted);
    ordering.then_with(|| (**there).cmp(key))
  })
}

impl Default for Node {
  fn default() -> Node {
    Node::piece(Vec::new())
  }
}

impl Node {
  fn piece(places: Vec<u32>) -> Node {
    let heads = Vec::new();
    Node::Leaf { heads, places }
  }

  fn len(&self) -> usize {
    match self {
      Node::Leaf { places, .. } => places.len(),
      Node::Inner(inner) => inner.counts.iter().map(|n| *n as usize).sum(),
    }
  }

  /// The head and the place of the key it is found by.
  fn first(&self) -> (u64, u32) {
    match self {
      Node::Leaf { heads, places } => (heads[0], places[0]),
      Node::Inner(inner) => (inner.heads[0], inner.firsts[0]),
    }
  }

  /// Of nodes in key order, none empty.
  fn above(children: Vec<Node>) -> Node {
    let (heads, firsts) = children.iter().map(Node::first).unzip();
    Node::Inner(Box::new(Inner {
      counts: children.iter().map(|c| c.len() as u32).collect(),
      heads,
      firsts,
      children,
    }))
  }

  /// Puts entry `place` where it goes; the right half of the node when it had
  /// to be split.
  fn insert(&mut self, place: u32, wanted: &Wanted<'_>) -> Option<Node> {
    let inner = match self {
      Node::Leaf { heads, places } => {
        let at = wanted.after(heads, places);
        if places.len() < LEAF {
          heads.insert(at, wanted.head);
          places.insert(at, place);
          return None;
        }
        // Keys that come in order leave full leaves behind.
        let half = if at == LEAF { LEAF } else { LEAF / 2 };
        let mut right = (Vec::with_capacity(LEAF), Vec::with_capacity(LEAF));
        right.0.extend(heads.drain(half..));
        right.1.extend(places.drain(half..));
        if at > half || half == LEAF {
          right.0.insert(at - half, wanted.head);
          right.1.insert(at - half, place);
        } else {
          heads.insert(at, wanted.head);
          places.insert(at, place);
        }
        let (heads, places) = right;
        return Some(Node::Leaf { heads, places });
      }
      Node::Inner(inner) => inner,
    };
    // One less than all of them goes to the first child too.
    let child = (wanted.after(&inner.heads, &inner.firsts)).saturating_sub(1);
    inner.counts[child] += 1;
    let right = inner.children[child].insert(place, wanted)?;
    let (count, (head, first)) = (right.len() as u32, right.first());
    inner.counts[child] -= count;
    inner.counts.insert(child + 1, count);
    inner.heads.insert(child + 1, head);
    inner.firsts.insert(child + 1, first);
    inner.children.insert(child + 1, right);
    if inner.children.len() <= CHILDREN {
      return None;
    }
    let half = CHILDREN / 2;
    Some(Node::Inner(Box::new(Inner {
      counts: inner.counts.split_off(half),
      heads: inner.heads.split_off(half),
      firsts: inner.firsts.split_off(half),
      children: inner.children.split_off(half),
    })))
  }

  /// Reads every head again.
  fn reread(&mut self, head: &impl Fn(&u32) -> u64) {
    match self {
      Node::Leaf { heads, places } => *heads = places.iter().map(head).collect(),
      Node::Inner(inner) => {
        inner.children.iter_mut().for_each(|c| c.reread(head));
        inner.heads = inner.firsts.iter().map(head).collect();
      }
    }
  }
}

impl Order {
  fn piece(places: Vec<u32>) -> Order {
    Order {
      root: Node::piece(places),
      ..Order::default()
    }
  }

  /// The leaf that holds entry `index` in key order, and where in it; past the
  /// end, some leaf and a place past its end.
  #[inline]
  fn leaf_of(&self, mut index: usize) -> (&[u32], usize) {
    let mut node = &self.root;
    loop {
      let inner = match node {
        Node::Leaf { places, .. } => return (places, index),
        Node::Inner(inner) => inner,
      };
      let mut child = 0;
      while index >= inner.counts[child] as usize && child + 1 < inner.counts.len() {
        index -= inner.counts[child] as usize;
        child += 1;
      }
      node = &inner.children[child];
    }
  }

  #[inline]
  fn nth(&self, index: usize) -> Option<u32> {
    let (leaf, at) = self.leaf_of(index);
    leaf.get(at).copied()
  }

  /// Sorts in entry `i` of the list, which is not in yet.
  fn add(&mut self, list: &[Entry], i: usize) {
    let key = &*list[i].0;
    if let Node::Leaf { heads, places } = &mut self.root
      && heads.is_empty()
      && std::mem::take(&mut self.copied)
    {
      count_work(places.len());
      let at = places.partition_point(|i| *list[*i as usize].0 < *key);
      return places.insert(at, i as u32);
    }
    let after = |i: &u32, alike: usize| head(&list[*i as usize].0.as_bytes()[alike..]);
    if let Node::Leaf { heads, places } = &self.root
      && let ([], [first, .., last]) = (&**heads, &**places)
    {
      // In one piece, and no longer: a tree with room in each node.
      count_work(places.len());
      self.alike = alike(&list[*first as usize].0, &list[*last as usize].0);
      self.shortened = 0;
      let leaf = |part: &[u32]| Node::Leaf {
        heads: part.iter().map(|i| after(i, self.alike)).collect(),
        places: part.to_vec(),
      };
      let mut level: Vec<Node> = places.chunks(LEAF / 4 * 3).map(leaf).collect();
      while level.len() > 1 {
        let mut nodes = level.into_iter();
        level = Vec::new();
        while nodes.len() > 0 {
          level.push(Node::above(nodes.by_ref().take(CHILDREN / 4 * 3).collect()));
        }
      }
      self.root = level.pop().expect("more than one entry");
    }
    if key.as_bytes().get(..self.alike) != Some(&list[0].0.as_bytes()[..self.alike]) {
      // A few times to what is alike still, then to nothing: keys made for it
      // could have every one of them read again and again.
      self.shortened += 1;
      let left = if self.shortened < 4 {
        alike(key, &list[0].0)
      } else {
        0
      };
      count_work(i);
      self.alike = left;
      self.root.reread(&|i| after(i, left));
    }
    let wanted = Wanted {
      list,
      key,
      head: head(&key.as_bytes()[self.alike..]),
    };
    if let Some(right) = self.root.insert(i as u32, &wanted) {
      let left = std::mem::take(&mut self.root);
      self.root = Node::above(vec![left, right]);
    }
  }

  /// With the entries from `from` on sorted in, all together.
  fn merged(self, list: &[Entry], from: usize) -> Order {
    let added = list.len() - from;
    count_work(list.len() + added * (added.ilog2() as usize + 1));
    let before = match self.root {
      Node::Leaf { places, .. } => places,
      Node::Inner(_) => {
        let mut places = Vec::with_capacity(from);
        while places.len() < from {
          places.extend_from_slice(self.leaf_of(places.len()).0);
        }
        places
      }
    };
    let added = sort_added(list, from);
    // Each run of the ones before, then the one added that goes after it.
    let mut order = Vec::with_capacity(list.len());
    let mut from = 0;
    for i in added {
      let key = &*list[i as usize].0;
      let to = from + before[from..].partition_point(|j| *list[*j as usize].0 < *key);
      order.extend_from_slice(&before[from..to]);
      order.push(i);
      from = to;
    }
    order.extend_from_slice(&before[from..]);
    Order::piece(order)
  }
}

#[cfg(test)]
thread_local! {
  /// Entries hashed, compared, merged or sorted to keep tables in order.
  static WORK: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// For the test that says how much work an added key can cause.
#[inline(always)]
fn count_work(_entries: usize) {
  #[cfg(test)]
  WORK.set(WORK.get() + _entries);
}

/// The places of the entries from `from` on, by key. Most keys of one table
/// start alike, so they are told apart by the eight bytes after what all of
/// them start with, side by side, and only then by the keys themselves.
fn sort_added(list: &[Entry], from: usize) -> Vec<u32> {
  let added = &list[from..];
  let Some(((first, _), others)) = added.split_first() else {
    return Vec::new();
  };
  let first = first.as_bytes();
  let alike = others.iter().fold(first.len(), |alike, (key, _)| {
    let pairs = first[..alike].iter().zip(key.as_bytes());
    pairs.take_while(|(a, b)| a == b).count()
  });
  let mut keys: Vec<(u64, u32)> = Vec::with_capacity(added.len());
  for (i, (key, _)) in added.iter().enumerate() {
    keys.push((head(&key.as_bytes()[alike..]), (from + i) as u32));
  }
  let key = |i: u32| &list[i as usize].0;
  keys.sort_unstable_by(|(x, i), (y, j)| x.cmp(y).then_with(|| key(*i).cmp(key(*j))));
  keys.into_iter().map(|(_, i)| i).collect()
}

/// Every entry in key order.
struct EntriesIter<'a> {
  list: &'a [Entry],
  order: Option<&'a Order>,
  left: std::ops::Range<usize>,
  /// What is left of the leaves of `order` the two ends are in.
  front: std::slice::Iter<'a, u32>,
  back: std::slice::Iter<'a, u32>,
}

impl<'a> Iterator for EntriesIter<'a> {
  type Item = &'a Entry;

  #[inline]
  fn next(&mut self) -> Option<&'a Entry> {
    let i = self.left.next()?;
    let Some(order) = self.order else {
      return Some(&self.list[i]);
    };
    if self.front.len() == 0 {
      let (leaf, at) = order.leaf_of(i);
      self.front = leaf[at..].iter();
    }
    self.front.next().map(|i| &self.list[*i as usize])
  }

  fn size_hint(&self) -> (usize, Option<usize>) {
    self.left.size_hint()
  }
}

impl DoubleEndedIterator for EntriesIter<'_> {
  #[inline]
  fn next_back(&mut self) -> Option<Self::Item> {
    let i = self.left.next_back()?;
    let Some(order) = self.order else {
      return Some(&self.list[i]);
    };
    if self.back.len() == 0 {
      let (leaf, at) = order.leaf_of(i);
      self.back = leaf[..=at].iter();
    }
    self.back.next_back().map(|i| &self.list[*i as usize])
  }
}

impl Clone for Entries {
  fn clone(&self) -> Entries {
    match &self.index {
      Some(index) if self.list.len() > SORTED => Entries {
        list: self.list.clone(),
        index: Some(Box::new(index.copied(&self.list))),
        by_turns: AtomicBool::new(false),
      },
      _ => self.copied_in_order(0),
    }
  }
}

impl Entries {
  /// A copy that is sorted, with room for as many more.
  fn copied_in_order(&self, room: usize) -> Entries {
    let mut list = Vec::with_capacity(self.list.len() + room);
    match self.index.as_ref().and_then(|i| i.sorted_in(&self.list)) {
      None => list.extend_from_slice(&self.list),
      Some(order) => {
        while list.len() < self.list.len() {
          let leaf = order.leaf_of(list.len()).0;
          list.extend(leaf.iter().map(|i| self.list[*i as usize].clone()));
        }
      }
    }
    Entries {
      list,
      index: None,
      by_turns: AtomicBool::new(true),
    }
  }

  /// A copy with `key` set. For one more key, copying an index and what goes
  /// with it costs more than moving entries, up to some size.
  #[inline(never)]
  fn copied_with(&self, key: &Arc<str>, value: Var) -> Entries {
    if self.find(key).is_some() {
      let mut copy = self.clone();
      copy.insert(key, value);
      return copy;
    }
    let mut copy = if self.index.is_none() || self.list.len() <= COPIED {
      self.copied_in_order(1)
    } else {
      let mut list = Vec::with_capacity(self.list.len() + 1);
      list.extend_from_slice(&self.list);
      Entries {
        list,
        index: self.index.as_ref().map(|i| Box::new(i.copied(&self.list))),
        by_turns: AtomicBool::new(false),
      }
    };
    if copy.index.is_some() {
      copy.insert(key, value);
    } else if let Err(i) = search_to_add(&copy.list, key) {
      copy.list.insert(i, (key.clone(), value));
    }
    copy
  }

  fn sorted(list: Vec<Entry>) -> Entries {
    Entries {
      list,
      index: None,
      by_turns: AtomicBool::new(false),
    }
  }

  /// A sorted table is read in key order: one that would get an index with
  /// the next key is taken to be read so between additions.
  #[inline]
  fn read_in_order(&self) {
    if self.list.len() == INDEXED {
      self.by_turns.store(true, Relaxed);
    }
  }

  fn iter(&self) -> EntriesIter<'_> {
    self.read_in_order();
    self.in_order(self.index.as_ref().and_then(|i| i.order(&self.list)))
  }

  fn in_order<'a>(&'a self, order: Option<&'a Order>) -> EntriesIter<'a> {
    EntriesIter {
      order,
      left: 0..self.list.len(),
      list: &self.list,
      front: [].iter(),
      back: [].iter(),
    }
  }

  #[inline]
  fn find(&self, key: &str) -> Option<&Var> {
    let at = match &self.index {
      None => search(&self.list, key).ok()?,
      Some(index) => index.find(&self.list, key).1.ok()?,
    };
    Some(&self.list[at].1)
  }

  /// The place in the list of entry `index` in key order.
  #[inline]
  fn place(&self, index: usize) -> usize {
    match &self.index {
      None => index,
      Some(i) => i.ordered(&self.list, index),
    }
  }

  #[inline]
  fn nth(&self, index: usize) -> Option<&Entry> {
    match self.index {
      None => {
        self.read_in_order();
        self.list.get(index)
      }
      Some(_) => self.nth_indexed(index),
    }
  }

  /// Out of the loop that reads entries of records.
  #[inline(never)]
  fn nth_indexed(&self, index: usize) -> Option<&Entry> {
    self.list.get(self.place(index))
  }

  fn insert(&mut self, key: &Arc<str>, value: Var) {
    if let Some(index) = &mut self.index {
      let (hash, found) = index.find(&self.list, key);
      let slot = match found {
        Ok(i) => return self.list[i].1 = value,
        Err(slot) => slot,
      };
      if self.list.len() >= SORTED || !*index.asked.get_mut() {
        return self.push(key, value, hash, slot);
      }
      self.sort();
      self.by_turns = AtomicBool::new(true);
    }
    let count = self.list.len();
    match search_to_add(&self.list, key) {
      Ok(i) => self.list[i].1 = value,
      // At the end it moves none.
      Err(i) if count < INDEXED || count < SORTED && (*self.by_turns.get_mut() || i == count) => {
        self.list.insert(i, (key.clone(), value));
      }
      Err(_) => {
        let index = self.index.insert(Box::new(Index::new(&self.list)));
        let (hash, found) = index.find(&self.list, key);
        self.push(key, value, hash, found.err().flatten());
      }
    }
  }

  /// Adds a key the index does not have, whose hash and slot these are.
  fn push(&mut self, key: &Arc<str>, value: Var, hash: u32, slot: Option<usize>) {
    self.list.push((key.clone(), value));
    let Some(index) = &mut self.index else {
      unreachable!("a table with an index")
    };
    index.added(&self.list);
    let count = self.list.len();
    match slot {
      Some(slot) if count * 4 <= index.slots.len() * 3 => index.point(slot, hash, count - 1),
      // Full, or a key out of reach.
      _ => index.fill(&self.list, count + 1),
    }
  }

  /// Puts the list itself in key order, without an index.
  fn sort(&mut self) {
    let Some(index) = self.index.take() else {
      return;
    };
    let Some(order) = index.sorted_in(&self.list) else {
      return;
    };
    count_work(self.list.len());
    // Where each entry goes.
    let mut to = vec![0; self.list.len()];
    let mut place = 0;
    while place < to.len() {
      for i in order.leaf_of(place).0 {
        to[*i as usize] = place;
        place += 1;
      }
    }
    for i in 0..to.len() {
      while to[i] != i {
        let there = to[i];
        self.list.swap(i, there);
        to.swap(i, there);
      }
    }
  }

  /// The entries, sorted.
  fn into_sorted(mut self) -> Vec<Entry> {
    self.sort();
    self.list
  }
}

impl Default for Table {
  fn default() -> Table {
    Table::of(TableRepr::Map(Arc::default()))
  }
}

impl Table {
  fn of(repr: TableRepr) -> Table {
    Table(repr)
  }

  /// Adds a reference to this table's storage, for a bitwise copy of it
  /// (`clone_value`).
  ///
  /// # Safety
  /// The reference belongs to a copy that is dropped once.
  #[inline(always)]
  unsafe fn retain(&self) {
    // SAFETY: the caller's copy owns the new reference.
    unsafe {
      match &self.0 {
        TableRepr::Struct { slots, .. } => Arc::increment_strong_count(Arc::as_ptr(slots)),
        TableRepr::Map(entries) => Arc::increment_strong_count(Arc::as_ptr(entries)),
      }
    }
  }

  /// Drops this table's reference to its storage (`drop_value`).
  ///
  /// # Safety
  /// The table must not be used or dropped afterwards.
  #[inline(always)]
  unsafe fn release(&self) {
    // SAFETY: the caller gives up this table's reference.
    unsafe {
      match &self.0 {
        TableRepr::Struct { slots, .. } => Arc::decrement_strong_count(Arc::as_ptr(slots)),
        TableRepr::Map(entries) => Arc::decrement_strong_count(Arc::as_ptr(entries)),
      }
    }
  }

  pub fn new() -> Table {
    Table::default()
  }

  /// This table's [`Storage`], and whether another table shares it.
  fn storage(&self) -> (Storage, bool) {
    match &self.0 {
      TableRepr::Struct { shape, slots } => (
        Storage(Arc::as_ptr(slots) as *const (), Some(*shape)),
        Arc::strong_count(slots) > 1,
      ),
      TableRepr::Map(entries) => (
        Storage(Arc::as_ptr(entries) as *const (), None),
        Arc::strong_count(entries) > 1,
      ),
    }
  }

  pub fn builder() -> TableBuilder {
    TableBuilder::default()
  }

  /// A struct table of `shape`, with one value per key in the shape's
  /// (sorted) key order. Panics if the counts differ: a caller bug, like a
  /// struct literal with a missing field.
  pub fn with_shape(shape: Shape, values: impl IntoIterator<Item = Var>) -> Table {
    let slots: Arc<[Var]> = values.into_iter().collect();
    assert_eq!(
      slots.len(),
      shape.len(),
      "table of shape {shape} needs {} values",
      shape.len()
    );
    Table::of(TableRepr::Struct { shape, slots })
  }

  /// A struct table of `shape` holding `slots`, in the shape's key order.
  /// Panics if the counts differ, as [`Table::with_shape`].
  pub(crate) fn with_slots(shape: Shape, slots: Arc<[Var]>) -> Table {
    assert_eq!(
      slots.len(),
      shape.len(),
      "table of shape {shape} needs {} values",
      shape.len()
    );
    Table::of(TableRepr::Struct { shape, slots })
  }

  /// The key shape of a struct table; `None` for a map table.
  pub fn shape(&self) -> Option<Shape> {
    match &self.0 {
      TableRepr::Struct { shape, .. } => Some(*shape),
      TableRepr::Map(_) => None,
    }
  }

  /// This table as a struct table of its own keys (interning the shape);
  /// nested tables are converted too. Same contents, same storage when it
  /// already is one.
  pub fn into_struct(self) -> Table {
    let var = Var::from_table(self);
    match StructTables::default()
      .convert(&var)
      .unwrap_or(var)
      .into_table()
    {
      Ok(table) => table,
      Err(_) => unreachable!("a table converts to a table"),
    }
  }

  /// A builder holding this table's entries, to derive a changed table.
  /// Takes the storage when no other table shares it; otherwise copies
  /// the entries, sharing their keys and values.
  pub fn into_builder(self) -> TableBuilder {
    TableBuilder(match self.0 {
      TableRepr::Map(entries) => Arc::unwrap_or_clone(entries).into_sorted(),
      TableRepr::Struct { shape, slots } => shape
        .keys()
        .iter()
        .cloned()
        .zip(slots.iter().cloned())
        .collect(),
    })
  }

  pub fn len(&self) -> usize {
    match &self.0 {
      TableRepr::Struct { slots, .. } => slots.len(),
      TableRepr::Map(entries) => entries.list.len(),
    }
  }

  pub fn is_empty(&self) -> bool {
    self.len() == 0
  }

  /// Out of line: inlined into the VM's run loop (its `Take` arm), it grew
  /// the loop and its register pressure and slowed every instruction (VM
  /// suite, 2026-10-09; `docs/runtime-performance-overview.md` lesson 6).
  #[inline(never)]
  pub fn get(&self, key: &str) -> Option<&Var> {
    match &self.0 {
      TableRepr::Struct { shape, slots } => match shape.index_of(key) {
        Some(i) => Some(&slots[i]),
        None => None,
      },
      TableRepr::Map(entries) => entries.find(key),
    }
  }

  /// The value at `index` in key order: the slot of a struct table, the
  /// entry of a map table. Compose resolves a literal key on a fixed table
  /// to its index (golden path §7.3); a map value admitted by a fixed type
  /// has exactly the type's keys, so its sorted entries are the slots.
  #[inline]
  pub fn slot(&self, index: usize) -> Option<&Var> {
    match &self.0 {
      TableRepr::Struct { slots, .. } => slots.get(index),
      TableRepr::Map(entries) => match entries.nth(index) {
        Some((_, v)) => Some(v),
        None => None,
      },
    }
  }

  /// The key at `index` in key order (the iteration shards' table entries).
  pub fn key_at(&self, index: usize) -> Option<&Arc<str>> {
    match &self.0 {
      TableRepr::Struct { shape, .. } => shape.keys().get(index),
      TableRepr::Map(entries) => entries.nth(index).map(|(k, _)| k),
    }
  }

  pub fn contains_key(&self, key: &str) -> bool {
    self.get(key).is_some()
  }

  /// Entries in key order.
  pub fn iter(&self) -> Iter<'_> {
    Iter(match &self.0 {
      TableRepr::Struct { shape, slots } => IterRepr::Struct(shape.keys().iter().zip(slots.iter())),
      TableRepr::Map(entries) => IterRepr::Map(entries.iter()),
    })
  }

  /// Keys in sorted order.
  pub fn keys(&self) -> Keys<'_> {
    Keys(self.iter())
  }

  /// Values in key order.
  pub fn values(&self) -> Values<'_> {
    Values(self.iter())
  }

  /// How many tables share this storage. For tests that check snapshot
  /// sharing and release; not a stable API.
  #[doc(hidden)]
  pub fn storage_owners(&self) -> usize {
    match &self.0 {
      TableRepr::Struct { slots, .. } => Arc::strong_count(slots),
      TableRepr::Map(entries) => Arc::strong_count(entries),
    }
  }

  /// The slots of a struct table of `shape` when nothing else shares them,
  /// for a constructor to overwrite in place (docs/values-and-types.md §7).
  pub(crate) fn unique_slots(&mut self, shape: Shape) -> Option<&mut [Var]> {
    match &mut self.0 {
      TableRepr::Struct { shape: s, slots } if *s == shape => sole(slots),
      _ => None,
    }
  }

  fn from_sorted(entries: Vec<Entry>) -> Table {
    Table::of(TableRepr::Map(Arc::new(Entries::sorted(entries))))
  }

  /// Whether another table holds the same storage: changing this one copies
  /// it first.
  pub(crate) fn is_shared(&self) -> bool {
    self.storage().1
  }

  /// `slot`, of a struct table only: no call, for the VM's loop.
  #[inline(always)]
  pub(crate) fn struct_slot(&self, index: usize) -> Option<&Var> {
    match &self.0 {
      TableRepr::Struct { slots, .. } => slots.get(index),
      TableRepr::Map(_) => None,
    }
  }

  /// The slot at `index` of a struct table nothing else shares.
  #[inline(always)]
  pub(crate) fn sole_slot(&mut self, index: usize) -> Option<&mut Var> {
    match &mut self.0 {
      TableRepr::Struct { slots, .. } => sole(slots)?.get_mut(index),
      TableRepr::Map(_) => None,
    }
  }

  /// The value at `index` in key order, to change; the storage is copied
  /// first when it is shared.
  #[inline]
  pub(crate) fn slot_mut(&mut self, index: usize) -> Option<&mut Var> {
    match &mut self.0 {
      TableRepr::Struct { slots, .. } => {
        if sole(slots).is_none() {
          *slots = slots.iter().cloned().collect();
        }
        sole(slots).expect("just copied").get_mut(index)
      }
      TableRepr::Map(entries) => {
        // A copy may keep its entries in other places.
        let entries = sole_or_copied(entries);
        let at = entries.place(index);
        Some(&mut entries.list.get_mut(at)?.1)
      }
    }
  }

  /// Sets the value at `key`, adding the key if the table has none; the
  /// storage is copied first when it is shared. A struct table that gets a
  /// new key becomes a map.
  pub(crate) fn set(&mut self, key: &Arc<str>, value: Var) {
    if let TableRepr::Struct { shape, slots } = &self.0 {
      if let Some(i) = shape.index_of(key) {
        *self.slot_mut(i).expect("a slot per key") = value;
        return;
      }
      let first = shape.keys().iter().cloned().zip(slots.iter().cloned());
      self.0 = TableRepr::Map(Arc::new(Entries::sorted(first.collect())));
    }
    let TableRepr::Map(entries) = &mut self.0 else {
      unreachable!("just made one")
    };
    match sole(entries) {
      Some(entries) => entries.insert(key, value),
      None => *entries = Arc::new(entries.copied_with(key, value)),
    }
  }
}

/// A table's entries in key order.
pub struct Iter<'a>(IterRepr<'a>);

enum IterRepr<'a> {
  Struct(std::iter::Zip<std::slice::Iter<'a, Arc<str>>, std::slice::Iter<'a, Var>>),
  Map(EntriesIter<'a>),
}

impl<'a> Iterator for Iter<'a> {
  type Item = (&'a str, &'a Var);

  #[inline]
  fn next(&mut self) -> Option<(&'a str, &'a Var)> {
    match &mut self.0 {
      IterRepr::Struct(zip) => match zip.next() {
        Some((k, v)) => Some((&**k, v)),
        None => None,
      },
      IterRepr::Map(entries) => match entries.next() {
        Some((k, v)) => Some((&**k, v)),
        None => None,
      },
    }
  }

  fn size_hint(&self) -> (usize, Option<usize>) {
    match &self.0 {
      IterRepr::Struct(zip) => zip.size_hint(),
      IterRepr::Map(entries) => entries.size_hint(),
    }
  }
}

impl DoubleEndedIterator for Iter<'_> {
  #[inline]
  fn next_back(&mut self) -> Option<Self::Item> {
    match &mut self.0 {
      IterRepr::Struct(zip) => match zip.next_back() {
        Some((k, v)) => Some((&**k, v)),
        None => None,
      },
      IterRepr::Map(entries) => match entries.next_back() {
        Some((k, v)) => Some((&**k, v)),
        None => None,
      },
    }
  }
}

impl ExactSizeIterator for Iter<'_> {}

/// A table's keys in sorted order ([`Table::keys`]).
pub struct Keys<'a>(Iter<'a>);

impl<'a> Iterator for Keys<'a> {
  type Item = &'a str;

  #[inline]
  fn next(&mut self) -> Option<&'a str> {
    match self.0.next() {
      Some((k, _)) => Some(k),
      None => None,
    }
  }

  fn size_hint(&self) -> (usize, Option<usize>) {
    self.0.size_hint()
  }
}

impl DoubleEndedIterator for Keys<'_> {
  #[inline]
  fn next_back(&mut self) -> Option<Self::Item> {
    match self.0.next_back() {
      Some((k, _)) => Some(k),
      None => None,
    }
  }
}

impl ExactSizeIterator for Keys<'_> {}

/// A table's values in key order ([`Table::values`]).
pub struct Values<'a>(Iter<'a>);

impl<'a> Iterator for Values<'a> {
  type Item = &'a Var;

  #[inline]
  fn next(&mut self) -> Option<&'a Var> {
    match self.0.next() {
      Some((_, v)) => Some(v),
      None => None,
    }
  }

  fn size_hint(&self) -> (usize, Option<usize>) {
    self.0.size_hint()
  }
}

impl DoubleEndedIterator for Values<'_> {
  #[inline]
  fn next_back(&mut self) -> Option<Self::Item> {
    match self.0.next_back() {
      Some((_, v)) => Some(v),
      None => None,
    }
  }
}

impl ExactSizeIterator for Values<'_> {}

/// Something sorted by a string key, for [`search`].
pub(crate) trait Keyed {
  fn key(&self) -> &str;
}

impl<V> Keyed for (Arc<str>, V) {
  #[inline(always)]
  fn key(&self) -> &str {
    &self.0
  }
}

impl Keyed for Arc<str> {
  #[inline(always)]
  fn key(&self) -> &str {
    self
  }
}

/// Binary search of `items`, sorted by key, for `key`: `Ok` with its index,
/// or `Err` with where it would go (as `slice::binary_search`). Written out
/// so the runtime's key lookups take no closure, and most comparisons no
/// call: two keys mostly differ in their first eight bytes.
#[inline]
pub(crate) fn search<K: Keyed>(items: &[K], key: &str) -> std::result::Result<usize, usize> {
  let wanted = head(key.as_bytes());
  if key.len() > 8
    && let Some(first) = items.first()
    && head(first.key().as_bytes()) == wanted
  {
    // Where one longer key starts as this one does, most do.
    return halving(items, |there| there.key().cmp(key));
  }
  halving(items, |there| {
    let there = there.key();
    match head(there.as_bytes()).cmp(&wanted) {
      Ordering::Equal if there.len().max(key.len()) <= 8 => there.len().cmp(&key.len()),
      Ordering::Equal => there.cmp(key),
      different => different,
    }
  })
}

/// `binary_search_by` that stops when it comes upon the one: the standard one
/// goes on to the end, without a branch, and a comparison of keys is dearer
/// than a branch.
#[inline(always)]
fn halving<T>(items: &[T], of: impl Fn(&T) -> Ordering) -> std::result::Result<usize, usize> {
  let (mut low, mut high) = (0, items.len());
  while low < high {
    let mid = low + (high - low) / 2;
    match of(&items[mid]) {
      Ordering::Less => low = mid + 1,
      Ordering::Greater => high = mid,
      Ordering::Equal => return Ok(mid),
    }
  }
  Err(low)
}

/// The first eight bytes as a number that orders as they do; zeros after a
/// shorter text, so two may be alike and the texts not.
#[inline]
fn head(text: &[u8]) -> u64 {
  // The first and the last bytes of a short one, each where it goes: where
  // they overlap they agree.
  let end = 8 * (8 - text.len().min(8)) as u32;
  if let Some(first) = text.first_chunk() {
    u64::from_be_bytes(*first)
  } else if let (Some(first), Some(last)) = (text.first_chunk(), text.last_chunk()) {
    let (first, last) = (u32::from_be_bytes(*first), u32::from_be_bytes(*last));
    u64::from(first) << 32 | u64::from(last) << end
  } else if let (Some(first), Some(last)) = (text.first_chunk(), text.last_chunk()) {
    let (first, last) = (u16::from_be_bytes(*first), u16::from_be_bytes(*last));
    u64::from(first) << 48 | u64::from(last) << end
  } else {
    text.first().map_or(0, |b| u64::from(*b) << 56)
  }
}

impl<'a> IntoIterator for &'a Table {
  type Item = (&'a str, &'a Var);
  type IntoIter = Iter<'a>;
  fn into_iter(self) -> Iter<'a> {
    self.iter()
  }
}

impl<K: Into<Arc<str>>> FromIterator<(K, Var)> for Table {
  /// A repeated key keeps the last value.
  fn from_iter<I: IntoIterator<Item = (K, Var)>>(entries: I) -> Table {
    let mut builder = TableBuilder::new();
    for (k, v) in entries {
      builder.insert(k, v);
    }
    builder.build()
  }
}

impl From<Table> for Var {
  fn from(t: Table) -> Var {
    Var::from_table(t)
  }
}

/// Representation-independent: equal contents are equal (with `Var`'s
/// bitwise float identity), whichever representation holds them.
impl PartialEq for Table {
  fn eq(&self, other: &Table) -> bool {
    SameValues::default().tables(self, other)
  }
}

impl Eq for Table {}

impl Hash for Table {
  fn hash<H: Hasher>(&self, state: &mut H) {
    self.len().hash(state);
    for (k, v) in self.iter() {
      k.hash(state);
      v.hash(state);
    }
  }
}

impl fmt::Debug for Table {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_map().entries(self.iter()).finish()
  }
}

/// Builds a [`Table`] (a map table); a repeated key keeps the last value.
/// Entries are kept sorted, so inserting keys in order appends.
#[derive(Debug, Default)]
pub struct TableBuilder(Vec<(Arc<str>, Var)>);

impl TableBuilder {
  pub fn new() -> TableBuilder {
    TableBuilder::default()
  }

  fn position(&self, key: &str) -> std::result::Result<usize, usize> {
    search(&self.0, key)
  }

  pub(crate) fn len(&self) -> usize {
    self.0.len()
  }

  /// How many entries come after `key` in key order.
  pub(crate) fn after(&self, key: &str) -> usize {
    let (Ok(at) | Err(at)) = self.position(key);
    self.0.len() - at
  }

  pub fn insert(&mut self, key: impl Into<Arc<str>>, value: Var) -> &mut TableBuilder {
    let key = key.into();
    match self.position(&key) {
      Ok(i) => self.0[i].1 = value,
      Err(i) => self.0.insert(i, (key, value)),
    }
    self
  }

  /// Removes a key, returning its value.
  pub fn remove(&mut self, key: &str) -> Option<Var> {
    match self.position(key) {
      Ok(i) => Some(self.0.remove(i).1),
      Err(_) => None,
    }
  }

  pub fn get(&self, key: &str) -> Option<&Var> {
    match self.position(key) {
      Ok(i) => Some(&self.0[i].1),
      Err(_) => None,
    }
  }

  pub fn with(mut self, key: impl Into<Arc<str>>, value: Var) -> TableBuilder {
    self.insert(key, value);
    self
  }

  pub fn build(self) -> Table {
    Table::from_sorted(self.0)
  }
}

impl Var {
  /// Human text (`Log`, `ToString`, `String.Format`), like 1.x's except
  /// that floats keep every digit:
  /// strings as they are (also inside sequences and tables), whole floats
  /// without `.0` (`3`, `[1 2.5]`), very large or small ones in exponent
  /// form. Not round-trippable: `Display` gives source syntax.
  pub fn text(&self) -> String {
    let mut out = String::new();
    write_text(self, &mut out);
    out
  }
}

/// A text of its own written by `write`, in one allocation of the right
/// size.
pub(crate) fn build_text<E>(
  write: impl FnOnce(&mut String) -> std::result::Result<(), E>,
) -> std::result::Result<Var, E> {
  write_then(write, Var::string)
}

/// `done` with a text put together by `write`, in a buffer the thread keeps.
#[inline]
pub(crate) fn write_then<T, E>(
  write: impl FnOnce(&mut String) -> std::result::Result<(), E>,
  done: impl FnOnce(&str) -> T,
) -> std::result::Result<T, E> {
  thread_local! {
    static BUFFER: std::cell::Cell<String> = const { std::cell::Cell::new(String::new()) };
  }
  /// A larger one is not kept.
  const KEPT: usize = if crate::SMALL { 256 } else { 1 << 14 };
  // Taken, so that a `write` that builds another text has its own.
  let mut buffer = BUFFER.take();
  buffer.clear();
  let written = write(&mut buffer);
  let result = written.map(|()| done(&buffer));
  if buffer.capacity() <= KEPT {
    BUFFER.set(buffer);
  }
  result
}

/// `*slot = text`, into the storage of the text `slot` holds when nothing
/// else holds that and it is as long: a text made again and again in one
/// place needs no storage of its own each time.
pub(crate) fn assign_text(slot: &mut Var, text: &str) {
  if let Var::String(old) = slot
    && old.len() == text.len()
    && let Some(old) = Arc::get_mut(old)
  {
    // SAFETY: a whole text over all of a text of its length leaves a text.
    unsafe { old.as_bytes_mut() }.copy_from_slice(text.as_bytes());
    return;
  }
  assign(slot, Var::string(text));
}

/// Two texts as one, or two byte strings, copied once: put together first
/// and then moved into shared storage, a text that grows piece by piece
/// took a fifth longer.
pub(crate) fn concat_bytes(first: &[u8], second: &[u8]) -> Arc<[u8]> {
  let mut both = Arc::<[u8]>::new_uninit_slice(first.len() + second.len());
  let to = Arc::get_mut(&mut both).expect("just allocated");
  let (a, b) = to.split_at_mut(first.len());
  a.write_copy_of_slice(first);
  b.write_copy_of_slice(second);
  // SAFETY: the two halves are all of it, and each was written whole.
  unsafe { both.assume_init() }
}

pub(crate) fn concat_text(first: &str, second: &str) -> Arc<str> {
  let both = concat_bytes(first.as_bytes(), second.as_bytes());
  // SAFETY: two texts in a row are one; `str` is laid out as its bytes, which
  // is how the standard library converts these too.
  unsafe { Arc::from_raw(Arc::into_raw(both) as *const str) }
}

/// An Int's decimal text, without an allocation.
pub(crate) struct Decimal {
  digits: [u8; 20],
  start: u8,
}

impl Decimal {
  #[inline]
  pub(crate) fn new(n: i64) -> Decimal {
    let mut out = Decimal {
      digits: [0; 20],
      start: 20,
    };
    // Two digits a division (from Gemini's entry, dc86d09).
    let mut rest = n.unsigned_abs();
    while rest >= 100 {
      out.pair((rest % 100) as usize);
      rest /= 100;
    }
    if rest >= 10 {
      out.pair(rest as usize);
    } else {
      out.push(b'0' + rest as u8);
    }
    if n < 0 {
      out.push(b'-');
    }
    out
  }

  #[inline(always)]
  fn push(&mut self, digit: u8) {
    self.start -= 1;
    self.digits[self.start as usize] = digit;
  }

  #[inline(always)]
  fn pair(&mut self, n: usize) {
    const PAIRS: [[u8; 2]; 100] = {
      let mut pairs = [[0; 2]; 100];
      let mut n = 0;
      while n < 100 {
        pairs[n] = [b'0' + (n / 10) as u8, b'0' + (n % 10) as u8];
        n += 1;
      }
      pairs
    };
    self.start -= 2;
    let at = self.start as usize;
    self.digits[at..at + 2].copy_from_slice(&PAIRS[n]);
  }

  pub(crate) fn as_str(&self) -> &str {
    // SAFETY: only ASCII digits and a sign are written from `start` on.
    // Checking it made conversions and texts a tenth slower.
    unsafe { std::str::from_utf8_unchecked(&self.digits[self.start as usize..]) }
  }
}

/// A float as human text: the shortest form that reads back as the same
/// value (`3.14159265358`, `6416.2715`, `0.1`), whole numbers without `.0`
/// (`3`, `-0`), exponent form only when very large or small (`1e20`).
/// 1.x rounded to six significant digits (`6416.27`); 2.0 keeps the exact
/// value, a listed deviation.
fn float_text(f: f64, out: &mut String) {
  use std::fmt::Write;
  // Whole, and not `-0`: the digits of the Int it is.
  if f.fract() == 0.0 && f.abs() < 1e16 && f != 0.0 {
    out.push_str(Decimal::new(f as i64).as_str());
    return;
  }
  let _ = if f == 0.0 {
    write!(out, "{f:.0}")
  } else if f != 0.0 && (f.abs() >= 1e16 || f.abs() < 1e-5) {
    write!(out, "{f:e}")
  } else {
    write!(out, "{f}")
  };
}

pub(crate) fn write_text(v: &Var, out: &mut String) {
  match v {
    Var::None => out.push_str("none"),
    Var::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
    Var::Int(i) => out.push_str(Decimal::new(*i).as_str()),
    Var::Float(f) => float_text(*f, out),
    Var::Float2(c) => vector(out, "@f2(", c.iter().map(|x| shortest(*x))),
    Var::Float3(c) => vector(out, "@f3(", c.iter().map(|x| shortest(*x))),
    Var::Float4(c) => vector(out, "@f4(", c.iter().map(|x| shortest(*x))),
    Var::String(s) => out.push_str(s),
    Var::Bytes(b) => bytes_text(b, out),
    Var::Object(o) => out.push_str(&o.to_string()),
    Var::Seq(items) => {
      out.push('[');
      for (i, item) in items.iter().enumerate() {
        if i > 0 {
          out.push(' ');
        }
        write_text(item, out);
      }
      out.push(']');
    }
    Var::Table(entries) => {
      out.push('{');
      for (i, (k, item)) in entries.iter().enumerate() {
        if i > 0 {
          out.push(' ');
        }
        out.push_str(k);
        out.push_str(": ");
        write_text(item, out);
      }
      out.push('}');
    }
  }
}

fn vector(out: &mut String, open: &str, components: impl Iterator<Item = f64>) {
  out.push_str(open);
  for (i, x) in components.enumerate() {
    if i > 0 {
      out.push(' ');
    }
    float_text(x, out);
  }
  out.push(')');
}

/// An f32 as the f64 its shortest decimal form denotes, so 0.1f32 prints
/// `0.1`, not `0.10000000149011612`.
fn shortest(f: f32) -> f64 {
  f.to_string().parse().unwrap_or(f64::from(f))
}

/// Source syntax: `none`, `true`, `42`, `1.5`, `"text"`, `[1 2]`,
/// `{key: value}`, `@f3(1.0 2.0 3.0)`.
impl fmt::Display for Var {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    match self {
      Var::None => write!(f, "none"),
      Var::Bool(b) => write!(f, "{b}"),
      Var::Int(i) => write!(f, "{i}"),
      Var::Float(x) => write!(f, "{x:?}"),
      Var::Float2(v) => write!(f, "@f2({:?} {:?})", v[0], v[1]),
      Var::Float3(v) => write!(f, "@f3({:?} {:?} {:?})", v[0], v[1], v[2]),
      Var::Float4(v) => write!(f, "@f4({:?} {:?} {:?} {:?})", v[0], v[1], v[2], v[3]),
      Var::String(s) => write!(f, "{:?}", &***s),
      Var::Bytes(b) => {
        let mut text = String::new();
        bytes_text(b, &mut text);
        f.write_str(&text)
      }
      Var::Object(o) => write!(f, "{}", ***o),
      Var::Seq(items) => {
        write!(f, "[")?;
        for (i, item) in items.iter().enumerate() {
          if i > 0 {
            write!(f, " ")?;
          }
          write!(f, "{item}")?;
        }
        write!(f, "]")
      }
      Var::Table(entries) => {
        write!(f, "{{")?;
        for (i, (k, v)) in entries.iter().enumerate() {
          if i > 0 {
            write!(f, " ")?;
          }
          write!(f, "{}: {v}", crate::types::key_text(k))?;
        }
        write!(f, "}}")
      }
    }
  }
}

/// Identity equality: floats compare by bit pattern, so `Var` can be part of
/// cache keys (parameter values). Not the language's `Is` semantics.
impl PartialEq for Var {
  fn eq(&self, other: &Var) -> bool {
    match (self, other) {
      (Var::None, Var::None) => true,
      (Var::Bool(a), Var::Bool(b)) => a == b,
      (Var::Int(a), Var::Int(b)) => a == b,
      (Var::Float(a), Var::Float(b)) => a.to_bits() == b.to_bits(),
      (Var::Float2(a), Var::Float2(b)) => same_bits(&a.0, &b.0),
      (Var::Float3(a), Var::Float3(b)) => same_bits(&a.0, &b.0),
      (Var::Float4(a), Var::Float4(b)) => same_bits(&a.0, &b.0),
      (Var::String(a), Var::String(b)) => a == b,
      (Var::Bytes(a), Var::Bytes(b)) => a == b,
      (Var::Object(a), Var::Object(b)) => a.id() == b.id(),
      (Var::Seq(a), Var::Seq(b)) => SameValues::default().seqs(a, b),
      (Var::Table(a), Var::Table(b)) => SameValues::default().tables(a, b),
      _ => false,
    }
  }
}

/// One equality check: the pairs of shared sequences or tables already
/// found equal, by [`Storage`], so two values built from copies of one
/// value compare in what they hold, not in what they expand to. Only equal
/// pairs are remembered: the first unequal pair ends the check.
#[derive(Default)]
struct SameValues(Seen<(Storage, Storage), ()>);

impl SameValues {
  fn eq(&mut self, a: &Var, b: &Var) -> bool {
    match (a, b) {
      (Var::Seq(a), Var::Seq(b)) => self.seqs(a, b),
      (Var::Table(a), Var::Table(b)) => self.tables(a, b),
      _ => a == b,
    }
  }

  fn seqs(&mut self, a: &Arc<Vec<Var>>, b: &Arc<Vec<Var>>) -> bool {
    if Arc::ptr_eq(a, b) {
      return true;
    }
    if a.len() != b.len() {
      return false;
    }
    let storage = |items: &Arc<Vec<Var>>| {
      (
        Storage(Arc::as_ptr(items) as *const (), None),
        Arc::strong_count(items) > 1,
      )
    };
    self.remember(storage(a), storage(b), |same| {
      a.iter().zip(b.iter()).all(|(a, b)| same.eq(a, b))
    })
  }

  fn tables(&mut self, a: &Table, b: &Table) -> bool {
    match (&a.0, &b.0) {
      (TableRepr::Struct { shape: s, slots: x }, TableRepr::Struct { shape: t, slots: y }) => {
        if s != t {
          return false;
        }
        if Arc::ptr_eq(x, y) {
          return true;
        }
      }
      (TableRepr::Map(x), TableRepr::Map(y)) if Arc::ptr_eq(x, y) => return true,
      _ => {}
    }
    if a.len() != b.len() {
      return false;
    }
    self.remember(a.storage(), b.storage(), |same| match (&a.0, &b.0) {
      // Same shape (checked above): the slots line up.
      (TableRepr::Struct { slots: x, .. }, TableRepr::Struct { slots: y, .. }) => {
        x.iter().zip(y.iter()).all(|(v, w)| same.eq(v, w))
      }
      // Either representation iterates its keys in order.
      _ => a
        .iter()
        .zip(b.iter())
        .all(|((k, v), (l, w))| k == l && same.eq(v, w)),
    })
  }

  /// `compare()`, remembered when both sides' storage is shared elsewhere.
  /// A [`Storage`] holds a struct table's shape, so a pair decides its
  /// keys too.
  fn remember(
    &mut self,
    (a, a_shared): (Storage, bool),
    (b, b_shared): (Storage, bool),
    compare: impl FnOnce(&mut Self) -> bool,
  ) -> bool {
    let shared = a_shared && b_shared;
    if shared && self.0.get(&(a, b)).is_some() {
      return true;
    }
    let same = compare(self);
    if same && shared {
      self.0.insert((a, b), ());
    }
    same
  }
}

fn same_bits(a: &[f32], b: &[f32]) -> bool {
  for (x, y) in a.iter().zip(b) {
    if x.to_bits() != y.to_bits() {
      return false;
    }
  }
  true
}

impl Eq for Var {}

impl Hash for Var {
  fn hash<H: Hasher>(&self, state: &mut H) {
    std::mem::discriminant(self).hash(state);
    match self {
      Var::None => {}
      Var::Bool(v) => v.hash(state),
      Var::Int(v) => v.hash(state),
      Var::Float(v) => v.to_bits().hash(state),
      Var::Float2(v) => {
        for x in v.iter() {
          x.to_bits().hash(state);
        }
      }
      Var::Float3(v) => {
        for x in v.iter() {
          x.to_bits().hash(state);
        }
      }
      Var::Float4(v) => {
        for x in v.iter() {
          x.to_bits().hash(state);
        }
      }
      Var::String(v) => v.hash(state),
      Var::Bytes(v) => v.hash(state),
      Var::Object(o) => o.id().hash(state),
      Var::Seq(v) => v.hash(state),
      Var::Table(v) => v.hash(state),
    }
  }
}

/// Bytes as text: `@bytes(` and two lowercase hex digits per byte, `)`. No
/// source literal reads it back yet (like the vector forms).
fn bytes_text(bytes: &[u8], out: &mut String) {
  use std::fmt::Write;
  out.reserve(8 + 2 * bytes.len());
  out.push_str("@bytes(");
  for b in bytes {
    let _ = write!(out, "{b:02x}");
  }
  out.push(')');
}

/// `*slot = value` for the VM and the engine's step, as 1.x's `destroyVar`:
/// a plain old value is overwritten in place, anything else is dropped out
/// of line. Hot code calls this instead of assigning, so its code never
/// depends on whether the compiler inlines `Var`'s drop, which every
/// variant owning storage makes larger (adding `Bytes` stopped it being
/// inlined, and the whole VM suite got 10 to 88 percent slower,
/// 2026-10-09).
#[inline(always)]
pub(crate) fn assign(slot: &mut Var, value: Var) {
  if slot.is_plain() {
    // SAFETY: the old value owns nothing, so not dropping it leaks nothing.
    unsafe { std::ptr::write(slot, value) }
  } else {
    assign_slow(slot, value);
  }
}

#[inline(never)]
fn assign_slow(slot: &mut Var, value: Var) {
  drop_value(std::mem::replace(slot, value));
}

/// The slow paths' drop and clone: matched here, with each storage's
/// reference count handled in place, rather than through `Var`'s drop and
/// clone (which are calls once not inlined). Their size is off the hot
/// path: the VM's `Set` reaches them out of line (`assign_copy_slow`), so a
/// new storage kind's arms never enter `inline::run` (lesson 9 in
/// docs/runtime-performance-overview.md).
#[inline(always)]
fn drop_value(value: Var) {
  let value = ManuallyDrop::new(value);
  // SAFETY: each storage loses the one reference this value held, once, and
  // the value is not dropped again (`ManuallyDrop`). Through the storage's
  // pointer rather than its `Arc`, so the value stays in registers: only
  // the last reference's free needs memory (a cold call).
  unsafe {
    match &*value {
      Var::String(s) => Arc::decrement_strong_count(Arc::as_ptr(&**s)),
      Var::Seq(items) => Arc::decrement_strong_count(Arc::as_ptr(&**items)),
      Var::Table(table) => table.release(),
      Var::Bytes(bytes) => Arc::decrement_strong_count(Arc::as_ptr(&**bytes)),
      Var::Object(object) => Arc::decrement_strong_count(Arc::as_ptr(&**object)),
      _ => {}
    }
  }
}

#[inline(always)]
fn clone_value(value: &Var) -> Var {
  // SAFETY: the copy's bits are the value's, and its storage gains the
  // reference the copy holds. One whole-value copy whatever the variant,
  // rather than rebuilding each variant field by field.
  unsafe {
    match value {
      Var::String(s) => Arc::increment_strong_count(Arc::as_ptr(&**s)),
      Var::Seq(items) => Arc::increment_strong_count(Arc::as_ptr(&**items)),
      Var::Table(table) => table.retain(),
      Var::Bytes(bytes) => Arc::increment_strong_count(Arc::as_ptr(&**bytes)),
      Var::Object(object) => Arc::increment_strong_count(Arc::as_ptr(&**object)),
      _ => {}
    }
    std::ptr::read(value)
  }
}

/// A copy of a value (`Clone for Var`), as `assign` is for overwriting: a
/// plain value bit for bit in place, anything else cloned out of line.
#[inline(always)]
pub(crate) fn copy(value: &Var) -> Var {
  if value.is_plain() {
    // SAFETY: a plain value owns nothing; its bits are a whole value.
    unsafe { std::ptr::read(value) }
  } else {
    copy_slow(value)
  }
}

#[inline(never)]
fn copy_slow(value: &Var) -> Var {
  clone_value(value)
}

/// `*slot = value.clone()` when either owns storage (the caller tested
/// that): the copy, then the old value released, with the references
/// counted in place. The VM's heap `Set` (`vm::copy_into`).
///
/// # Safety
/// Both are a value nothing else changes meanwhile. `value` may be part of
/// what `slot` holds, and go with it: so these are no references.
#[inline(always)]
pub(crate) unsafe fn assign_copy_owning(slot: *mut Var, value: *const Var) {
  // SAFETY: the caller's; the read of `value` ends before anything is
  // released.
  unsafe {
    let copied = clone_value(&*value);
    drop_value(std::mem::replace(&mut *slot, copied));
  }
}

/// A sequence's items to change in place, copied first when they are
/// shared (copy on write, as `Arc::make_mut`). The copy is one allocation
/// with room to grow, as the push that usually follows would make it, and
/// copies the items bit for bit before counting the references the
/// copies hold, rather than cloning one item at a time.
#[inline(always)]
pub(crate) fn seq_mut(items: &mut Arc<Vec<Var>>) -> &mut Vec<Var> {
  if Arc::get_mut(items).is_none() {
    unshare_seq(items);
  }
  // SAFETY: the items are not shared (checked, or just copied), and the
  // `&mut` keeps them so; nothing holds a weak reference to a sequence.
  unsafe { &mut *(Arc::as_ptr(items) as *mut Vec<Var>) }
}

#[inline(never)]
fn unshare_seq(items: &mut Arc<Vec<Var>>) {
  let len = items.len();
  let mut copy: Vec<Var> = Vec::with_capacity((len * 2).max(4));
  // SAFETY: the bits are copied into fresh room, then every item owning
  // storage gets the reference its copy holds (which cannot fail or
  // unwind: a reference count, a `Shape` copy) before the length covers
  // them.
  unsafe {
    std::ptr::copy_nonoverlapping(items.as_ptr(), copy.as_mut_ptr(), len);
    for item in items.iter() {
      if !item.is_plain() {
        std::mem::forget(clone_value(item));
      }
    }
    copy.set_len(len);
  }
  *items = Arc::new(copy);
}

#[cfg(test)]
mod tests {
  use super::*;

  /// The storage counts `seq_mut` and `assign_copy` maintain by hand: every
  /// heap kind, each representation of a table, plain values among them.
  #[test]
  fn hand_counted_copies_keep_storage_counts() {
    let text: Arc<str> = Arc::from("text");
    let inner = Arc::new(vec![Var::Int(1)]);
    let bytes: Arc<[u8]> = Arc::from(&b"ab"[..]);
    let map = Var::table([("k", Var::Int(1))]);
    let shape = Shape::new(["a"]);
    let fixed = Var::from_table(Table::with_shape(shape, [Var::Int(2)]));
    let items = vec![
      Var::from_string(text.clone()),
      Var::Int(7),
      Var::from_seq(inner.clone()),
      Var::from_bytes(bytes.clone()),
      map.clone(),
      fixed.clone(),
      Var::float4(1.0, 2.0, 3.0, 4.0),
    ];
    let mut shared = Arc::new(items);
    let original = shared.clone();
    seq_mut(&mut shared).push(Var::Int(8));
    assert!(!Arc::ptr_eq(&shared, &original));
    assert_eq!(original.len(), 7);
    assert_eq!(shared.len(), 8);
    assert_eq!(&shared[..7], &original[..]);
    assert!(shared.capacity() >= 14);
    assert_eq!(Arc::strong_count(&text), 3);
    assert_eq!(Arc::strong_count(&inner), 3);
    assert_eq!(Arc::strong_count(&bytes), 3);
    // Unique now: changed in place, nothing copied.
    let before = Arc::as_ptr(&shared);
    seq_mut(&mut shared).push(Var::Int(9));
    assert_eq!(Arc::as_ptr(&shared), before);

    let mut slot = Var::Int(0);
    for value in [
      &original[0],
      &original[2],
      &original[3],
      &original[4],
      &original[5],
      &Var::Int(3),
    ] {
      // SAFETY: two values of the test, and nothing else reaches them.
      unsafe { assign_copy_owning(&mut slot, value) };
      assert_eq!(&slot, value);
    }
    assert_eq!(Arc::strong_count(&text), 3);
    assert_eq!(Arc::strong_count(&inner), 3);
    assert_eq!(Arc::strong_count(&bytes), 3);
    // SAFETY: two values of the test, and nothing else reaches them.
    unsafe { assign_copy_owning(&mut slot, &original[0]) };
    assert_eq!(Arc::strong_count(&text), 4);
    // Over itself (the VM skips this, `Set` of a slot's own value) and onto
    // a copy of the same storage.
    let same = slot.clone();
    // SAFETY: two values of the test, and nothing else reaches them.
    unsafe { assign_copy_owning(&mut slot, &same) };
    assert_eq!(Arc::strong_count(&text), 5);
    drop((slot, same, shared, original));
    assert_eq!(Arc::strong_count(&text), 1);
    assert_eq!(Arc::strong_count(&inner), 1);
    assert_eq!(Arc::strong_count(&bytes), 1);
    drop((map, fixed));
  }

  /// A map table grown key by key against a sorted list: whatever order the
  /// keys come in, through every way to read it, and shared copies kept.
  #[test]
  fn a_table_grown_by_key_stays_sorted() {
    let count = if cfg!(miri) { 300 } else { 3000 };
    let orders: [fn(usize) -> usize; 3] = [|i| i, |i| 9999 - i, |i| i * 7919 % 10007];
    for order in orders {
      let mut table = Table::new();
      let mut model = std::collections::BTreeMap::new();
      let mut kept = None;
      for i in 0..count {
        // Every third sets a key that is there.
        let key = format!("k{:05}", order(if i % 3 == 2 { i / 2 } else { i }));
        table.set(&Arc::from(&*key), Var::Int(i as i64));
        model.insert(key, i as i64);
        if i == count / 2 {
          kept = Some((table.clone(), model.clone()));
        }
      }
      for (table, model) in [(table, model), kept.expect("halfway")] {
        assert_eq!(table.len(), model.len());
        assert_eq!(table.iter().len(), model.len());
        let same = |((k, v), (l, w)): ((&str, &Var), (&String, &i64))| k == l && *v == Var::Int(*w);
        assert!(table.iter().zip(&model).all(same));
        assert!(table.iter().rev().zip(model.iter().rev()).all(same));
        for (i, (key, n)) in model.iter().enumerate() {
          assert_eq!(table.get(key), Some(&Var::Int(*n)));
          assert_eq!(table.key_at(i).map(|k| &**k), Some(&**key));
          assert_eq!(table.slot(i), Some(&Var::Int(*n)));
        }
        assert_eq!((table.get("none"), table.slot(model.len())), (None, None));
        let rebuilt: Table = model.iter().map(|(k, n)| (&**k, Var::Int(*n))).collect();
        assert_eq!(rebuilt, table);
        assert_eq!(table.into_builder().build(), rebuilt);
      }
    }
    // A table built whole, longer than a run, then grown.
    let mut long: Table = (0..999).map(|i| (format!("{i:04}"), Var::Int(i))).collect();
    long.set(&Arc::from("0500x"), Var::None);
    assert_eq!(
      (long.len(), long.key_at(501).map(|k| &**k)),
      (1000, Some("0500x"))
    );
  }

  /// Read in key order between additions, by every reader, with a copy kept
  /// from before that must not see what is added after.
  #[test]
  fn the_order_of_keys_is_right_whenever_it_is_asked_for() {
    let count = if cfg!(miri) { 60 } else { 600 };
    for (every, step) in [(1, 7), (7, 1), (13, 401), (97, 599)] {
      let mut table = Table::new();
      let mut model = std::collections::BTreeMap::new();
      for i in 0..count {
        let key = format!("{}{}", "ab".repeat(i % 3), i * step % 601);
        table.set(&Arc::from(&*key), Var::Int(i as i64));
        model.insert(key, i as i64);
        if i % every != 0 {
          continue;
        }
        let keys = |t: &Table| t.keys().map(String::from).collect::<Vec<_>>();
        let sorted: Vec<String> = model.keys().cloned().collect();
        assert_eq!(keys(&table), sorted, "after {i}");
        let last = sorted.len() - 1;
        assert_eq!(table.key_at(last).map(|k| &**k), Some(&*sorted[last]));
        // A value set by its place in key order, and a copy.
        *table.slot_mut(last).expect("the last") = Var::Int(-1);
        model.insert(sorted[last].clone(), -1);
        let mut copy = table.clone();
        copy.set(&Arc::from("ab"), Var::None);
        assert_eq!(copy.len(), table.len() + 1);
        assert_eq!(keys(&table), sorted);
        assert_eq!(table.slot(last), Some(&Var::Int(-1)));
      }
    }
  }

  /// Every way the entries can be kept, against a sorted map: the table in
  /// each round after a key was added, and all of it now and then.
  #[test]
  fn keys_added_and_read_in_order_by_turns() {
    let count: usize = if cfg!(miri) { 400 } else { 12_000 };
    let orders: [fn(usize) -> String; 5] = [
      |i| format!("key_{i:06}"),
      |i| format!("key_{:06}", 99_999 - i),
      |i| format!("key_{:06}", i * 7919 % 100_003),
      // What they start with alike gets shorter, and most of them end there.
      |i| match i % 100 {
        99 => "a".repeat(200 - i / 100),
        _ => format!("{}{:04}", "a".repeat(200), i * 7919 % 100_003),
      },
      // Alike in eight bytes, and zeros at the end.
      |i| format!("same_as_{}{}", i * 31 % 1009, "\0".repeat(i / 1009)),
    ];
    for order in orders {
      let mut table = Table::new();
      let mut model = std::collections::BTreeMap::new();
      for i in 0..count {
        let key = order(i);
        table.set(&Arc::from(&*key), Var::Int(i as i64));
        model.insert(key, i as i64);
        let ends = [model.first_key_value(), model.last_key_value()];
        for (place, end) in [0, model.len() - 1].into_iter().zip(ends) {
          let read = (table.key_at(place).map(|k| &**k), table.slot(place));
          let (key, n) = end.expect("not empty");
          assert_eq!(read, (Some(&**key), Some(&Var::Int(*n))), "after {i}");
        }
        if i.is_multiple_of(count / 7) || i + 1 == count {
          let same = |((k, v), (l, w)): ((&str, &Var), (&String, &i64))| {
            k == l && *v == Var::Int(*w) && table.get(l) == Some(v)
          };
          assert!(table.iter().zip(&model).all(same), "after {i}");
          assert!(table.iter().rev().zip(model.iter().rev()).all(same));
          assert_eq!(table.iter().count(), model.len());
          // From both ends at once, to where they meet.
          let mut ends = table.keys();
          let mut met = 0;
          while let (Some(a), b) = (ends.next(), ends.next_back()) {
            assert!(b.is_none_or(|b| a < b));
            met += 1 + usize::from(b.is_some());
          }
          assert_eq!(met, model.len());
          let placed = |(i, k): (usize, &String)| table.key_at(i).is_some_and(|a| **a == **k);
          assert!(model.keys().enumerate().all(placed));
        }
      }
    }
  }

  /// A copy is made to change it, whichever way its entries were kept.
  #[test]
  fn a_copy_changes_alone() {
    let sizes: &[usize] = match cfg!(miri) {
      true => &[5, 17, 60, 140],
      false => &[1, 5, 16, 17, 60, 128, 129, 500, 1024, 1025, 3000],
    };
    let keys = |t: &Table| t.keys().map(String::from).collect::<Vec<_>>();
    for &size in sizes {
      // Read in key order before it is copied, or not.
      for read in [false, true] {
        let mut table = Table::new();
        for i in 0..size {
          table.set(
            &Arc::from(format!("k{:04}", i * 7919 % 10_007)),
            Var::Int(i as i64),
          );
          if read {
            assert!(table.key_at(i / 2).is_some());
          }
        }
        for place in [0, size / 2, size - 1] {
          let mut copy = table.clone();
          *copy.slot_mut(place).expect("an entry") = Var::None;
          let changed = |(i, (a, b)): (usize, (&Var, &Var))| (a == b) == (i != place);
          assert!(
            (copy.values().zip(table.values()).enumerate()).all(changed),
            "{size} {place}"
          );
          let key = table.key_at(place).expect("an entry").clone();
          let mut copy = table.clone();
          copy.set(&key, Var::None);
          assert!(
            (copy.values().zip(table.values()).enumerate()).all(changed),
            "{size} {place}"
          );
          assert_eq!(copy.len(), size);
        }
        let mut sorted = keys(&table);
        assert!(sorted.is_sorted() && sorted.len() == size);
        let mut copy = table.clone();
        for key in ["k0000x", "a", "z", "k5", "k5"] {
          copy.set(&Arc::from(key), Var::Bool(true));
          if let Err(i) = sorted.binary_search_by(|k| (**k).cmp(key)) {
            sorted.insert(i, key.into());
          }
          assert_eq!(keys(&copy), sorted);
          assert_eq!(copy.get(key), Some(&Var::Bool(true)));
        }
        assert_eq!((table.len(), copy.len()), (size, size + 4));
        assert!(sorted.iter().all(|k| copy.get(k).is_some()));
        assert_eq!(keys(&copy.clone().into_builder().build()), sorted);
      }
    }
  }

  /// The work of keeping an order, counted: whatever a program does by turns,
  /// each key it adds causes at most so much of it, and a read none that an
  /// added key did not leave.
  #[test]
  fn the_work_of_an_order_is_in_what_is_added() {
    let work = |run: &mut dyn FnMut()| {
      WORK.set(0);
      run();
      WORK.get()
    };
    let orders: [fn(usize) -> String; 4] = [
      |i| format!("key_{i:07}"),
      |i| format!("key_{:07}", 9_999_999 - i),
      |i| format!("key_{:07}", i * 7919 % 100_003),
      |i| match i % 50 {
        49 => "a".repeat(1000usize.saturating_sub(i / 50)),
        _ => format!("{}{:07}", "a".repeat(1000), i * 7919 % 100_003),
      },
    ];
    let sizes: &[usize] = if cfg!(miri) {
      &[300]
    } else {
      &[300, 3000, 40_000]
    };
    for &size in sizes {
      let log = size.ilog2() as usize;
      for (o, order) in orders.iter().enumerate() {
        // The keys that are alike for long are slow to compare.
        let size = if o == 3 { size.min(5000) } else { size };
        for every in [1, 2, 3, 31, 33, 200, 1500] {
          let mut table = Table::new();
          let total = work(&mut || {
            for i in 0..size {
              table.set(&Arc::from(order(i)), Var::None);
              if i % every == 0 {
                assert!(table.key_at(i / 2).is_some());
              }
            }
          });
          let most = match every {
            1..=3 => 2 * log + 8,
            _ => 2 * log + 2 * MERGED,
          };
          assert!(total <= size * most, "{size} {o} {every}: {}", total / size);
          // Reading again is free, and so is a copy nothing is added to.
          let copies = work(&mut || {
            table.key_at(0);
          });
          assert!(copies <= every * (2 * log + 2) + 2 * size);
          let copies = work(&mut || {
            for _ in 0..10 {
              assert!(table.clone().key_at(0).is_some());
              let mut copy = table.clone();
              copy.slot_mut(0);
              assert!(table.key_at(1).is_some() && copy.key_at(1).is_some());
            }
          });
          assert_eq!(copies, 0);
        }
      }
    }
    // Copies of a table whose order nothing asked for: it is sorted once.
    let mut table = Table::new();
    let size = if cfg!(miri) { 300 } else { 5000 };
    for i in 0..size {
      table.set(&Arc::from(orders[2](i)), Var::None);
    }
    let copies = work(&mut || {
      for i in 0..100 {
        let mut copy = table.clone();
        copy.set(&Arc::from(format!("new {i}")), Var::None);
        assert!(copy.key_at(0).is_some());
      }
    });
    // Each puts one place among the others'.
    assert!(copies < (100 + 20) * size, "{}", copies / size);
    let mut copy = table.clone();
    let turns = work(&mut || {
      for i in size..2 * size {
        copy.set(&Arc::from(orders[2](i)), Var::None);
        assert!(copy.key_at(0).is_some());
      }
    });
    assert!(turns < 40 * size, "{}", turns / size);
  }

  /// Keys made to have hashes that begin their search at one place: the
  /// index goes over to a hash that nobody can make keys for.
  #[test]
  fn keys_that_collide_cost_no_more_than_a_few_steps() {
    let (bits, count) = if cfg!(miri) { (8, 70) } else { (11, 600) };
    let bad = (0u64..)
      .map(|i| format!("{i:x}"))
      .filter(|key| crate::hash::short(key.as_bytes()).trailing_zeros() >= bits);
    let bad: Vec<Arc<str>> = bad.take(count).map(Arc::from).collect();
    let mut table = Table::new();
    for (i, key) in bad.iter().enumerate() {
      table.set(key, Var::Int(i as i64));
    }
    let TableRepr::Map(entries) = &table.0 else {
      panic!("a table of its own keys")
    };
    let index = entries.index.as_ref().expect("a large one");
    assert!(index.secret.is_some(), "found a place for each in reach");
    for (i, key) in bad.iter().enumerate() {
      assert_eq!(table.get(key), Some(&Var::Int(i as i64)));
      assert_eq!(table.get(&format!("{key}.")), None);
    }
    let mut sorted = bad;
    sorted.sort();
    assert!(table.keys().eq(sorted.iter().map(|k| &**k)));
    // As many that are not made up stay with the fast one.
    let mut fair = Table::new();
    for i in 0..count {
      fair.set(&Arc::from(format!("key_{i}")), Var::None);
    }
    let TableRepr::Map(entries) = &fair.0 else {
      panic!("a table of its own keys")
    };
    let index = entries.index.as_ref().expect("a large one");
    assert!(index.secret.is_none());
  }

  #[test]
  fn keys_are_searched_for_in_the_order_of_texts() {
    let mut keys: Vec<Arc<str>> = [
      "",
      "\0",
      "a",
      "a\0",
      "a\0\0",
      "ab",
      "abc",
      "abcd",
      "abcde",
      "abcdef",
      "abcdefg",
      "abcdefgh",
      "abcdefgh\0",
      "abcdefghi",
      "abcdefgi",
      "b",
      "ba",
      "é",
      "éa",
      "\u{10ffff}",
      "zzzzzzzzz",
      "zzzzzzzzza",
    ]
    .map(Arc::from)
    .to_vec();
    keys.sort();
    for left_out in 0..keys.len() {
      let mut some = keys.clone();
      let gone = some.remove(left_out);
      assert_eq!(search(&some, &gone), Err(left_out), "{gone:?}");
      for (i, key) in some.iter().enumerate() {
        assert_eq!(search(&some, key), Ok(i), "{key:?}");
      }
    }
  }

  #[test]
  fn a_text_goes_into_storage_nothing_else_holds() {
    let mut slot = Var::string("1234");
    let at = |v: &Var| v.as_str().map(str::as_ptr);
    let before = at(&slot);
    assign_text(&mut slot, "5678");
    assert_eq!((slot.as_str(), at(&slot)), (Some("5678"), before));
    let kept = slot.clone();
    assign_text(&mut slot, "abcd");
    assert_eq!((kept.as_str(), slot.as_str()), (Some("5678"), Some("abcd")));
    assign_text(&mut slot, "longer");
    assert_eq!(slot.as_str(), Some("longer"));
    let mut number = Var::Int(3);
    assign_text(&mut number, "");
    assert_eq!(number.as_str(), Some(""));
  }

  #[test]
  fn decimals_are_the_standard_ones() {
    for n in [
      0,
      1,
      -1,
      9,
      10,
      -10,
      99,
      100,
      12345,
      i64::MAX,
      i64::MIN,
      i64::MIN + 1,
    ] {
      assert_eq!(Decimal::new(n).as_str(), n.to_string());
    }
  }

  #[test]
  fn text_prints_values_for_people() {
    let seq = |v: Vec<Var>| Var::from_seq(Arc::new(v));
    // Whole floats, strings and nesting as 1.x printed them; digits exact.
    assert_eq!(Var::Float(3.0).text(), "3");
    assert_eq!(Var::Float(0.1).text(), "0.1");
    assert_eq!(Var::Float(-0.0).text(), "-0");
    assert_eq!(Var::Float(1e20).text(), "1e20");
    // Exact, not 1.x's six significant digits (a listed deviation).
    assert_eq!(Var::Float(1234.56789012).text(), "1234.56789012");
    assert_eq!(
      Var::float4(6416.2715, 514.1416, 8.651538, 4.5194016).text(),
      "@f4(6416.2715 514.1416 8.651538 4.5194016)"
    );
    assert_eq!(
      seq(vec![Var::Float(1.0), Var::Float(2.5)]).text(),
      "[1 2.5]"
    );
    assert_eq!(
      seq(vec![Var::string("a"), Var::string("b c")]).text(),
      "[a b c]"
    );
    assert_eq!(
      Var::table([("k", Var::string("v")), ("n", Var::Float(2.0))]).text(),
      "{k: v n: 2}"
    );
    assert_eq!(Var::float3(1.0, 2.5, 0.1).text(), "@f3(1 2.5 0.1)");
    // f32 components print their shortest form, not their f64 expansion.
    assert_eq!(Var::float2(0.1, 0.2).text(), "@f2(0.1 0.2)");
    assert_eq!(Var::float2(0.1, 0.2).to_string(), "@f2(0.1 0.2)");
    // Display stays source syntax, round-trippable.
    for f in [
      3.0,
      -3.0,
      0.0,
      -0.0,
      1e15,
      9999999999999998.0,
      1e16,
      -1e15,
      2.5,
      f64::NAN,
      f64::INFINITY,
    ] {
      let whole = f.is_finite() && f.fract() == 0.0 && f.abs() < 1e16;
      if whole {
        assert_eq!(Var::Float(f).text(), format!("{f:.0}"));
      }
    }
    assert_eq!(Var::Float(3.0).to_string(), "3.0");
    assert_eq!(Var::string("a").to_string(), "\"a\"");
  }
}
