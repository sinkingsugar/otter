# Compiling source nobody trusts, within bounds

A design, 2026-12-28. Nothing here is built, and compiling has no bound. It is for the bar R5 of [runtime-recovery.md](runtime-recovery.md): any source of at most 64 KiB is compiled or refused within 1 s and 64 MiB. The donor is another entry of that round, dc86d09.

## 1. Where it stands

One process per source, one core, `otter check` (the last four: `otter run`), a limit of 3 GB. What is over the bar is in bold.

| Source | Size | Time | Memory | What it does |
|---|---:|---:|---:|---|
| `a?.b?.b…` | 63 KB | **5.2 s** | **1.9 GB** | a path taken again at each `?` |
| a function called through 16 levels, each with two input types | 1.3 KB | **over 5 s** | **over 3 GB** | 2^16 bodies |
| a body of 30 KB called 5,500 times | 65 KB | **over 4 s** | **over 2.9 GB** | the body copied into the caller each time |
| 350 functions called through one, 3,000 times | 58 KB | **over 4 s** | **over 2.8 GB** | the same |
| the same body, recursive, called 5,500 times | 65 KB | **over 4 s** | **over 2.9 GB** | not looked into |
| a record that holds the one before twice, 23 times, then a type error | 0.5 KB | **1.7 s** | **390 MB** | the type is a small graph, and is printed as a tree |
| `{[ x }` repeated | 65 KB | **1.3 s** | 20 MB | 1.0 GB of output: each error prints its whole line |
| `? ) ] }` repeated | 66 KB | **3.0 s** | 30 MB | 3.2 GB of output |
| unknown names | 66 KB | **1.6 s** | 10 MB | 0.4 GB of output, and suggestions for each |
| evaluations, each with a loop | 66 KB | **1.1 s** | 17 MB | each has a budget of its own, and there are hundreds |
| 5,000 names; a text of 21,000 parts; chains of names; a table of 5,000 keys | 66 KB | under 0.1 s | under 35 MB | |

Since then (2026-12-29) two rows end by a rule instead of by running out, and errors print less; no phase has a budget, and the bar is not met:

- the record that doubles is refused, `type-too-large`: a type has at most 65,536 parts written out;
- the function with two input types at each level is refused, `too-many-input-types`: at most 256 for one function;
- a diagnostic shows at most 400 characters of its line: 65 KB of `{[ x }`, of `? ) ] }` and of unknown names print 8, 27 and 15 MB, and take 0.2 to 0.9 s;
- functions that each call the one before twice no longer double the list of what they depend on, and strings nested in strings no longer overflow the parser. Neither was in the table.

The row of `a?.b?…` is as it was, 2.4 s and 1.9 GB on the machine of these figures. The four about bodies copied into callers were not looked at.

Two things are not about compiling and came up on the way:

- **Types leak while a program runs.** (Mended 2026-12-29: a message is written from the value and makes no type.) An error message that says what it got (`expected a sequence, got {…}`) makes the type of the value, and types stay for the life of the process. A loop that catches such an error 400,000 times, each with a record of another key, leaves 99 MB. Any program can do it, under any fuel limit that lets it loop.
- **The hash index of piece 1 had a slope**, mended since ([runtime-recovery.md](runtime-recovery.md) §8.5): adding a key and then looking at the first in key order merged all of them, for a few units of fuel. 200,000 times in turn took 3.2 to 3.5 s, where the binary of f9e0625's worktree takes 0.48 s.

## 2. Who owns a type

### 2.1 What stands in the way

`Type` and `Shape` are numbers into a registry of the process that keeps everything. An external host that was looked at has some 350 places that make or pass types by value, none that keeps one in a static, and none that calls `Type::desc`. `Copy` is what it relies on.

Three facts bound every design:

1. **`desc`, `as_table` and `Shape::keys` return `&'static`.** Safe code may keep such a reference for ever. If what it points to is ever freed, safe code reads freed memory. So with these three as they are, nothing they have handed out can be freed, however handles work. `Copy`, all of today's interface, and freeing everything cannot be had together. This is not a matter of cleverness.
2. **Values carry shapes out.** A record a program returns is its slots and a shape's number. The host may keep it after the program is gone, on another thread, inside an object. Nothing sees all copies of a value, so its shape has to be kept by the value itself.
3. **The process compares types from everywhere.** A host makes `Type::fixed_table([...])` and gives it to `Mesh::compile`; a tool is composed on one mesh and run on others. Equal types must have equal handles across meshes, so there has to be one registry, whoever owns what is in it.

### 2.2 Five ways

**A. Counted handles (the donor).** `Type` holds a reference; the registry holds weak ones.
- A handle after its owner: impossible. Across meshes: equal, one registry. Statics in descriptions: the primitives are constants.
- Costs: `Type` is not `Copy`. In the donor that reaches into every crate, and every host moves with it: `ctx.input()` used twice, types in closures, `accepts(ty)`. `desc(&self)` borrows, so hosts that keep the reference change too. Threads: every copy of a compound type is a locked add. Records: the shape moves into the slots' allocation: another layout for the loop, whose accesses to it piece 1 has just settled, and whose speed here is not known.
- The donor's own rough edge: a union past 128 members became `Any`, silently. That is a wrong type, and is not to be taken over.

**B. A registry for each mesh or session.** Handles name a registry and a place in it.
- Dropping is simple and complete. A handle after its owner is found out if registries are never numbered twice.
- Costs: fact 3. `Type::seq(x)` has no argument to say where; two meshes have two handles for `{a: Int}`, so comparing needs the structure, in `accepts`, in reload, in every cache key. `Tool` composes on one mesh and runs on others. Fact 2 is not solved at all. This one was dropped.

**C. One registry; those who need a type hold it; handles know their generation.** See §2.3.

**D. A cap and nothing else.** Everything stays as it is. A bounded compile is charged for what it adds to the registry, and past a total for the process every bounded compile is refused.
- No cost anywhere, no change to any interface, little work. Handles never die.
- Costs: whoever sends sources can use up the total, with programs that are each within bounds, and then nobody's compile until the process ends. At 1 MiB for each program and a total of 256 MiB that is 256 programs.

**E. Compile in a process of its own.** Bounds everything, with the system's help, and gives everything back.
- Costs: compiled code has pointers to native shards and cannot be sent across, so it would be compiled again or only checked. Not on phones, wasm or devices. A host can do this today for `check`, whatever is decided here.

| | A counted | B each mesh | C held, recommended | D cap |
|---|---|---|---|---|
| `Type: Copy` | no | yes | yes | yes |
| hosts' source as it is | no | no | yes | yes |
| gives memory back | all | all but shapes in values | all but what `desc` was asked for | none |
| a handle after its owner | impossible | refused | refused, by number and generation | impossible |
| comparing across meshes | a compare | by structure | a compare | a compare |
| cost to code nobody bounds | locked adds when composing | lookups | a bit test where a record is made, and in a record's length | none |
| cost to bounded code | the same | the same | two locked adds and 32 bytes for a record made | none |

### 2.3 The recommendation: C

**Handles.** `Type` and the public `Shape` become a place and a generation, 4 bytes each, still `Copy`, still constants for the primitives. When a description goes, its place gets the next generation. So an old handle never equals a new one and never finds another description. A place whose generations are used up is not used again.

**Permanent or held.** A description is permanent, as all are now, or held: it lives while something holds it. *A type is held only if source under a budget brought it about*: the frontend and compose make such types through constructors of their own, within the scope of a compile. The public constructors make permanent types from permanent parts, as today. So a host's `OnceLock<Type>`, first filled while some stranger's program composes, is as good after that program as before. That case would otherwise be the trap of any such design, since handles that are `Copy` do not say who depends on them.
- A public constructor given a held part, `Type::seq(ctx.input())`, makes a held type in the scope of the compile, or outside of one a permanent type, and then its parts too.
- Asking for a permanent type whose description is held makes that one permanent. The handle stays the same, so the two still compare equal.

**Who holds.** One `Arc` of a list of places, `Types`, for a compile. The program, the mesh, each compiled wire and function have it, and what the last of them drops is let go, by one pass under the registry's lock. A type two programs use is held by both. For code nobody bounds it is `None`.

**Values.** A record of a held shape has one slot more than keys, the last, and in it a value that holds the shape. It is private to `var.rs`. Cloning the storage on a write, dropping it and moving it do the right thing with no code for it, since they already do for any slot. A record of a permanent shape is as it is now. The length of a record comes from its shape when that is held: one bit of the shape's number says which. `Var`, the loop's `TakeSlot` and `SetSlot`, and `Shape`'s 4 bytes in a value stay as they are, since the generation is not needed where the value itself keeps the shape alive. *This has to be measured before it is accepted*: a bit test where a record is made is all that code nobody bounds should pay.

**`&'static`.** `desc`, `as_table` and `keys` stay, and *make what they are asked about permanent*, its parts with it. That is sound, and hosts need not change. What a program can make permanent this way is what native code of a host asks about, is charged to the compile, and is capped for the process as in D. Our own crates (some 60 places) use a new `Type::view()`, a reference that holds, so they make nothing permanent; hosts are pointed to it.

**A handle whose type is gone.** Equality says no. `Type::is_live` says so. `accepts` and `admits` say no. `Mesh::compile` refuses it with a diagnostic, `dropped-type`. `desc` cannot answer and panics with the reason. Never another type. A host that keeps a type of somebody's program beyond it, and only such a host, can come to this.

**Threads.** The scope of a compile is a thread-local set by a guard that cannot be sent; a compile runs on one thread. A mesh with a budget sets it for a tick too, so what a host's shard makes of values then is held for the tick. Composing takes the registry's lock as it does now.

**While running.** No message makes a type any more: what a value is gets written straight from the value, cut at a length. This is worth doing first and alone (§1).

**What stays leaked under C:** what hosts ask `desc` about, up to the cap; and 20 bytes for a place whose generations ran out, once in 2^32 uses.

## 3. The budget

### 3.1 Two numbers

The donor has eleven limits and counts no memory: that 64 MiB suffice is what its tests found, not what the limits say. Here there are two, in one object handed from phase to phase, and a third for the native stack.

- **Work**, in steps: something of a fixed size looked at or made. Not time, so a source is accepted or refused alike everywhere. A step has to take under 50 ns on the reference machine; the bench says what it does take, by phase. Work done inside a map, a sort or a comparison is charged by what goes in.
- **Memory**, in bytes that are live, charged before they are allocated.
- **Depth**, of brackets, flows, types and calls while composing: limits that exist (64, 48), with one for types.

### 3.2 A bound, not a hope

`Purse::reserve(bytes)` comes before every allocation whose size the source decides. A container that grows does it through `purse.grow(&mut vec, more)`, which charges the new capacity while the old is still charged, as it is in fact, and then gives back the old. What a phase leaves behind is given back when it is dropped.

That a place was forgotten must not depend on someone's attacking it. So in tests the allocator checks, *at every allocation of the compile's thread*, that what is live is at most what is charged and 1 MiB. A forgotten charge fails the first ordinary program that comes by with enough of it, and the generated programs of `tests/flat.rs` run under it too. The limit is then 48 MiB for a bar of 64.

What it does not cover: allocations a host's shard makes in its `compose`. It gets `ComposeCtx::charge(work, bytes)`; whoever writes one for strangers' programs has to use it.

### 3.3 By phase

| Phase | Work | Memory | Known holes to close |
|---|---|---|---|
| reading | a step for 64 bytes | each file's length, before it is read (`Files::read_within`) | the default reads the filesystem; bounded source gets no files unless the host gives some |
| lexing | a step a byte | tokens, by capacity | |
| parsing | a step for each token *looked at* | nodes | `table_ahead` looks to the end for each `{[`; a lenient path is taken again at each `?` |
| problems | names compared for a suggestion | kept problems, at most 32, then how many more there were | suggestions only for those kept; a printed line cut at 200 characters; a type at 2,000, whatever it holds |
| lowering | a step for each definition, and each step of a path copied | definitions, the values of constants as they are held | |
| `@if`, `#( )` | 16 units of fuel are a step, for all evaluations together; finding a failure by running it again is charged too | what they allocate, from the same purse: their fuel already counts each byte | today each has the whole budget to itself |
| composing | a step for a shard, for an instruction made or copied, for a part of a definition hashed or compared, for a dependency checked | instructions (48 bytes and what they own), nodes, the analysis, cache entries | hashing a definition at every call: once for each definition; comparing dependencies: by address first; `accepts` on types that share parts: remember pairs |
| types | a step for each part made or compared | descriptions, keys, the registry's entries and the program's list | |
| translating | a step for an instruction, *in each pass* | 16 + 12 bytes for an instruction and the translator's scratch | how many passes there are has no bound now: past eight, translate as `literal` does, in one; `last_read` looks through all slots each time |
| linking | a step for an instruction added | the image | see below |

Copying is charged where it happens, so inlining, one body for each input type, and flows appended to flows need no limits of their own.

**Translating** happens now when a flow first runs. For a bounded program it is part of compiling, so that it can fail as compiling does and running has nothing left to fail at.

**The flat image** belongs to a mesh and is made at the first call. It gets a limit in bytes. A group that does not fit runs on the engine's frames, with the same results and the same fuel: that way exists. A mesh with a budget does not empty its image when it is full, as one does now at 4,096 bodies. A program could make it do that at every call.

**The hash index.** A compose-time evaluation charges 48 bytes for a key it adds. With the list's spare room, the index and the two orders it is up to about 135. It is to be charged by capacity, as in §3.2. Working out the order is charged as the entries it goes over, when evaluating and under a run-time limit.

**Hash maps** of names use a fixed seed, and their comment says that this gives nothing away since a program can waste time anyway. With a budget that is no longer so. The maps a bounded compile fills from source get a random seed, and a test compiles under two seeds and compares all of what comes out.

### 3.4 The numbers

For 64 KiB of source: 10,000,000 steps, 48 MiB. Both are to be set from measurements of ordinary programs: ten times what the largest script of an external host needs, or more.

Bounds for *running* a program, its values above all, are not in this. Fuel under a run-time limit counts work and not sizes (runtime-recovery.md §7.3). The donor added limits on values to `Budget`. A host that runs strangers' programs needs those too, and they are a piece of their own.

## 4. What a host sees

```rust
/// Limits of one compile: of a program with all it includes, evaluates and composes.
#[non_exhaustive]
pub struct CompileLimits {
  pub source_bytes: usize,
  pub work: u64,
  pub memory: usize,
  /// Checked now and then; a slow machine then stops too. Not part of what is accepted elsewhere.
  pub deadline: Option<Duration>,
  pub cancel: Option<CancelToken>,
}
impl CompileLimits { pub fn untrusted() -> CompileLimits; }

Program::load_within(source, catalog, defines, files, &limits)
check_within(..)   Tool::load_within(..)   Session::set_compile_limits(Some(limits))
program.compile_used() -> CompileUsed { work, memory_peak, types }
```

A program loaded within limits keeps its purse: `compose`, `analyze`, `run` and the meshes made from it draw on what is left. A reload starts a new one.

Without limits there are none: every function of today does what it does today, with no default to run into. (The donor bounds everybody; one of its defaults is 2,048 keys in a table, and the table of 5,000 in §1 compiles today.) The purse is an `Option` looked at where a phase makes something, never while running. `bench/compose` has to stay within 1 %, with the allocations exactly as they are.

The diagnostic: phase as it was, code `compile-budget`, at the position that was being compiled:

> compiling this takes more than it may: 10000000 steps of work were used up while composing `F3`, called here

It ends the compile, is the only one of its code, and nothing in the language can catch it. An evaluation that hits *its own* limit reports `expansion-budget`, as now.

## 5. Tests

**Sources**, each of at most 64 KiB, each compiled or refused within 1 s and 64 MiB, counted by an allocator, their diagnostics printed as text and as JSON, on a native stack of 512 KiB:
- the donor's 22: brackets, texts and types nested; chains of constants; lenient paths; `{[`; floods of errors and of unknown names; constants doubled; hundreds of evaluations and `@if`s; the diamond of input types; unions; a type printed; large literals of each kind; chains of `When`;
- the rows of §1 that are not among them: a large body called often, plain, through another function and recursive;
- types that share parts, accepted and compared, not equal at the bottom;
- flows, `Match`es and `ForEach`es 48 deep, each with a large body; thousands of names that collide under the fixed seed;
- chains of names and records made to give the translator as many passes as it will take; more bodies than the image has room for, called in turn;
- a table grown by an evaluation, looked at in order after each key;
- includes: many, one often, one that includes itself, one larger than the limit;
- random cuts of the scripts in the repository, and those scripts with parts repeated until they are 64 KiB.

**Bounds that do not differ:** the same verdict and the same count of steps with and without the llvm flags, in debug builds and on wasm.

**What is given back:** 10,000 programs of distinct types, compiled, some run, dropped in any order on four threads: the registry and the heap are as before, within 64 KiB. The same with a record of each kept: just those shapes are there, and the records can be read, compared, changed and printed. A type kept beyond its program: every method, and `compile` with it. A static first filled in the middle of a bounded compile. All of it under Miri.

**Nothing else changes:** every program of the repository and the generated ones, with limits and without: equal in result, fuel and diagnostics.

**Faults to plant**, each to be caught: a phase's charge left out (one fault for each row of §3.3); a charge made after the allocation; the old capacity not counted while a container grows; the purse started again by `compose`; the second run of an evaluation not charged; an evaluation given the whole budget; the generation not compared; a place used again without the next generation; a wire that does not hold its types; the extra slot left out when a record's storage is copied; the extra slot seen by an iteration, a length or an equality; a public constructor that makes a held type of permanent parts; `desc` that makes the type permanent but not its parts; a type of two programs dropped with the first; the limit on passes taken away; the image emptied when it is full.

## 6. The order

Each compiles, passes everything, and can stop there.

| | Commit | Can break |
|---|---|---|
| 0 | the slope of the hash index (§1), in piece 1's own terms | iteration and its fuel |
| 1 | messages describe a value without making its type | texts of messages |
| 2 | what is slow for no reason, for everybody: lenient paths, `table_ahead`, the hash of a definition, dependencies by address, `accepts` with memory | which diagnostics come, and in what order |
| 3 | problems kept, lines and types printed up to a length | tools that read long messages; the text of `check --json` |
| 4 | the purse, the allocator that checks it, reading to lowering, `load_within` | nothing without limits |
| 5 | evaluations draw on it | which evaluation reports |
| 6 | composing and types draw on it | compose's allocations (`bench/compose`) |
| 7 | translating early, its passes, the image's limit | speed of a first run; which way calls run |
| 8 | the cap of D for what a bounded compile adds | nothing without limits. R5 is met from here on, for a process that does not live long |
| 9 | handles with a generation | the size of compiled code; hosts that take a handle apart |
| 10 | held types, `view`, and what holds them | a type let go too early: the tests of §5, Miri |
| 11 | shapes held by records | records' speed: P1 and P3 of runtime-recovery.md §8.1 again |

1 to 3 are worth having if nothing else is built. 9 to 11 are what gives memory back; if 11 costs records anything that can be measured without limits, 8 stands without them.

## 7. For the maintainer

1. **`&'static`.** Keep `desc`, `as_table` and `keys` as they are, with what a host asks about staying for ever, under a cap (recommended). Or let them return a reference that holds: nothing stays, and hosts that look into types change those places.
2. **C, or D for now.** D is commits 1 to 8. Is a process that has to be restarted after some hundreds of hostile programs good enough to begin with?
3. **Trusted reloads.** They leak types today, by a few for each edit that changes one. The same scopes could give those back in a `Session`. It would cost such programs what bounded ones pay for records. Off unless asked for?
4. **Limits on running**, on the size of values: a piece of its own, before a host runs strangers' programs. When?

## 8. Decided

2026-12-28, by the coordinating thread; the maintainer may still overrule each.

- **C** (§2.3), in the order of §6.
1. `desc`, `as_table` and `keys` keep their signatures. What they are asked about is permanent, under a cap.
2. Commits 1 to 8 first, then a stop. 9 to 11 are a later piece; measurements of records decide 11.
3. Trusted reloads stay as they are: freeing their types is off unless asked for.
4. Limits on values at run time are a piece of their own, directly after 8, and come before any host runs strangers' programs. (Done first, 2026-12-29: [run-limits.md](run-limits.md).)

Commit 0 is in.
