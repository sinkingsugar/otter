//! A call on the flat stack allocates nothing once the stack has grown
//! (docs/runtime-recovery.md, R1a), counted, not timed. A file of its own:
//! the counting allocator is the whole process's.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use otter_core::{Budget, Catalog, Mesh, Outcome, ShardDef, Var, WireDef, shards};
use otter_lang::{MemoryFiles, Program, Source};

struct Counting;
static COUNT: AtomicU64 = AtomicU64::new(0);

// SAFETY: the system's allocator, counted.
unsafe impl GlobalAlloc for Counting {
  unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
    COUNT.fetch_add(1, Relaxed);
    unsafe { System.alloc(layout) }
  }
  unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
    unsafe { System.dealloc(p, layout) }
  }
  unsafe fn realloc(&self, p: *mut u8, layout: Layout, size: usize) -> *mut u8 {
    COUNT.fetch_add(1, Relaxed);
    unsafe { System.realloc(p, layout, size) }
  }
}

#[global_allocator]
static ALLOC: Counting = Counting;

const PROGRAM: &str = "
@fn(Fib input: Int output: Int params: {} { = n
  n | If({IsLess(2)} {n} { n | Math.Subtract(1) | Fib = a  n | Math.Subtract(2) | Fib | Math.Add(a) }) })
@fn(Even input: Int output: Bool params: {} { = n  n | If({Is(0)} {true} {n | Math.Subtract(1) | Odd}) })
@fn(Odd input: Int output: Bool params: {} { = n  n | If({Is(0)} {false} {n | Math.Subtract(1) | Even}) })
@fn(Tak input: Int output: Int params: {y: Int z: Int} { = x
  x | If({IsLessEqual(y)} {z} {
    x | Math.Subtract(1) | Tak(y: y z: z) = a
    y | Math.Subtract(1) | Tak(y: z z: x) = b
    z | Math.Subtract(1) | Tak(y: x z: y) = c
    a | Tak(y: b z: c) }) })
@fn(Sum input: [Int] output: Int params: {from: Int to: Int} { = items
  to | Math.Subtract(from) = n
  n | If({IsLessEqual(1)} {items | Take(from)} {
    n | Math.Divide(2) | Math.Add(from) = mid
    items | Sum(from: from to: mid) = a
    items | Sum(from: mid to: to) = b
    a | Math.Add(b) }) })
@fn(FibMain input: Int output: Any params: {} { Fib })
@fn(EvenMain input: Int output: Any params: {} { Even })
@fn(TakMain input: Int output: Any params: {} { Tak(y: 6 z: 0) })
@fn(SumMain input: Int output: Any params: {} { = n  [1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16] | Sum(from: 0 to: n) })
";

#[test]
fn a_flat_call_allocates_nothing() {
  let program = Program::load_with(
    Source::new("t.otr", PROGRAM),
    &Catalog::new(&[shards::CATALOG]).unwrap(),
    &Default::default(),
    &MemoryFiles::default(),
  )
  .unwrap_or_else(|(_, d)| panic!("{d:?}"));
  for metered in [false, true] {
    for (main, small, large) in [
      ("FibMain", 5, 20),
      ("EvenMain", 5, 200),
      ("TakMain", 7, 12),
      ("SumMain", 2, 16),
    ] {
      let mut mesh = Mesh::new();
      for f in &program.lowered.functions {
        mesh.add_function(f.clone());
      }
      mesh.add_wire(WireDef {
        name: "main".into(),
        looped: false,
        flow: vec![ShardDef::call(main, vec![])],
      });
      let wire = mesh.compile("main", otter_core::Type::int()).unwrap();
      let mut allocations = |n: i64| {
        let running = Budget::default().start();
        let id = mesh.spawn(&wire, Var::Int(n)).unwrap();
        let before = COUNT.load(Relaxed);
        if metered {
          mesh.tick_budgeted(&running);
        } else {
          mesh.tick();
        }
        let count = COUNT.load(Relaxed) - before;
        assert!(matches!(mesh.take_outcome(id), Some(Outcome::Completed(_))));
        count
      };
      // Warm, then the same few for a handful of calls and for thousands.
      allocations(large);
      let (few, many) = (allocations(small), allocations(large));
      assert_eq!(few, many, "{main}, metered: {metered}");
      assert_eq!(mesh.flat_calls().1, 0, "{main} ran on frames");
    }
  }
}
