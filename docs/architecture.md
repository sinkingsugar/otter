# Architecture

How a script becomes something that runs, and how we know that it runs right. For whoever wants to change Otter or judge it. Reasons and measurements are in the documents linked at each step; [golden-path.md](golden-path.md) is the contract of the language's core.

```text
source ─▶ tokens, tree ─▶ wire and function definitions ─▶ composed wire ─▶ register code
          otter-lang      otter-lang                       otter-core       otter-core, at first run
                                                           shared, immutable
                                                                │
                                  mesh ─ instances ─ frames ─ one loop ─ flat stack of calls
```

## 1. From source to a composed wire

`otter-lang` reads the source with a hand-written lexer and parser that recover, so one run reports many problems. It lowers the tree to definitions (`WireDef`, `ShardDef`) and keeps where each came from.

`otter-core` *composes* them (`compose.rs`): it follows the pipeline, gives each shard the type of its input, asks it for the type of its output, resolves names to slots, checks that a variable is set before it is read, evaluates `#( )`, and flattens control flow and small functions into one list of instructions (`inline.rs`). Every error names a place. A function is composed once for its signature, whoever calls it; recursion needs a declared output type and nothing else.

The result, a `CompiledWire`, is immutable and shared. An instance has only its slots. That is why a thousand instances of a wire cost a thousand small frames and not a thousand compilations ([shards-2-compose-split.md](shards-2-compose-split.md)).

Composing depends only on what it is given: no files, clock or host. A shard says what it does (`ShardDesc`: types, parameters, effects, documentation), and the decoder, the catalog and the checks read that one description.

## 2. Register code

Composed instructions pass a value along a pipeline: "take this, add that, store it". They are what is shown, checked and counted, and they are not what runs. When a flow first runs, `vm/code.rs` translates it into instructions of 16 bytes that name their slots: `total = total + x`.

The translator knows at each point where the pipeline's value lies: in a slot, a constant, or a register of the loop. So loading is no instruction, an operation writes its result where it belongs, a comparison is one with its jump, and a value nobody reads again is moved, not copied. `vm/verify.rs` checks the result in builds with output checks: every slot within its frame, every jump to an instruction, and the one instruction that skips a type check only where every way to it has looked.

## 3. One loop

`vm::execute` runs all of it: on an engine's frame, on the flat stack, with or without a limit (three compiled copies of one source). There is no second tier and no generated machine code. An instruction does the plain case in place, say two integers, and hands the rest to a function outside the loop. Tags are checked at each read, so a wrong type is a slow path and never a misread value.

Where the compiler can be told to, every instruction ends in its own jump to the next (`.cargo/config.toml`). Without the flags a build tells the fifteen commonest apart first, which LLVM copies on its own.

**Fuel.** A limit counts composed instructions, whatever they were translated to: one unit each, and some work by size. A straight line is paid for when it is entered, and near the end the loop goes instruction by instruction, so a run stops at the exact unit ([runtime-recovery.md §7.3](runtime-recovery.md#73-how-fuel-is-charged)). With a limit on values too, whatever makes, copies or reads a value by its size leaves the loop and pays first ([run-limits.md](run-limits.md)).

## 4. Frames and the flat stack

The engine (`stackless/`) keeps each running flow in a frame of its own in an arena, and never recurses natively. A wire that waits is a frame that is not stepped; resuming goes to it directly, however deep it is nested. Mesh, instances, waits, cancellation and reloads live here. The same engine runs on native targets, WebAssembly and ESP-IDF.

A call that cannot wait needs none of that. Functions that keep no state and never suspend are linked into one image, and a call among them pushes two words and moves the base of the slots (`vm/stack.rs`, `stackless/flat.rs`). The depth limit and its error are the same as on frames.

A reload that edits a function installs a new table. A call site looks again at its next call, and a group of functions entered before ends as it began.

## 5. Values

A `Var` is 32 bytes: a tag and a number, or a counted reference to a text, sequence, table, byte string or host object. Copying one never copies what it refers to. Changing one changes it in place when nothing else refers to it and copies first when something does. So a script sees values, and pays for a copy only when two names really differ. When a value goes to its last reader it is moved, which is what makes "nothing else" common.

**Tables** have two forms with one behavior ([values-and-types.md](values-and-types.md)):

- A table whose keys are known when composing is a *shape* (its sorted keys, shared) and one slot a key. Reading a named field is an indexed load.
- A table with keys of its own keeps its entries sorted, up to 48 keys. Past that it has a hash index, and works its key order out when something asks for it; the order is a tree once keys and ordered reads take turns ([runtime-recovery.md §8.5](runtime-recovery.md#85-adding-keys-and-reading-them-in-order-by-turns)). The hash has no seed, so a program does the same work each time. Keys made to collide turn that one table over to a seeded hash. Iteration is in key order in every form.

Types and shapes are numbers into a registry of the process and are never freed. That is fine for a program's own scripts and is one reason why strangers' source is not safe to compile yet ([bounded-compiling.md](bounded-compiling.md)).

## 6. How it is held right

The VM uses `unsafe` for its slots and its stack. Every block says what it relies on, and the lint that asks for that is on. These are the checks:

- **Generated programs** (`otter-lang/tests/flat.rs`). A generator writes programs with functions, recursion, loops, records, tables, texts, failures and mesh variables. Each runs on the flat stack, on frames, and as *literal code*, and must give the same value, failure, mesh state and fuel, whole and cut short at points over its whole length. `FLAT_SEEDS=0..100000` runs more of them.
- **The literal oracle.** `Mesh::set_literal_code` translates one instruction at a time with none of the shortcuts. It is simple enough to be read, and it is what the shortcuts are held against.
- **Models.** Tables are held against a sorted map through every reader, in the orders that change their form; the work of keeping them in order is counted.
- **An allocator that counts** (`otter-lang/tests/limits.rs`): under limits, greedy and generated programs hold no more than their fuel allows, and give what they give without. `LIMIT_SEEDS=0..100000` runs more.
- **Planted faults.** For new code in the VM and the tables, faults are written in on purpose and the tests must notice. Those nothing noticed got a test, or an explanation in [runtime-recovery.md](runtime-recovery.md).
- **Miri**, under both of its models of references, on the VM's and the values' tests and on generated programs.
- **Gates** in CI: instructions and allocations per iteration, exact, on two architectures; the allocations of composing; the shape of the loop's machine code.

What they do not cover:

- The generated programs compare Otter with itself. An error in composing, which all three ways share, passes. The acceptance tests, whose results are written by hand, are for that.
- The generator writes no waits, spawns, host shards or reloads; those have tests of their own.
- Miri sees some hundred generated programs, not a hundred thousand, and on x86-64 only.
- A planted fault shows that a test can fail, not that there are no others.
- The flags' effect, and every time, was measured on x86-64 only. ESP32 runs in an emulator.

## 7. Where things are

| | |
|---|---|
| `otter-lang/src` | lexer, parser, lowering, `check`, `Program`, `Session`, `Tool` |
| `otter-core/src/compose.rs`, `inline.rs`, `compose_time.rs` | composing, its instructions, `#( )` and metering |
| `otter-core/src/vm/` | `code.rs` translates, `mod.rs` is the loop, `stack.rs` the calls, `verify.rs` |
| `otter-core/src/stackless/` | the engine, its arena, the mesh, the image of flat calls |
| `otter-core/src/var.rs`, `types.rs` | values and tables, types and shapes |
| `otter-core/src/shards/` | the core's shards; most implement `LeafShard` |
