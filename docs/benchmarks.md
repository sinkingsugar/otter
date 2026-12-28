# Benchmarks

Small programs, timed in Otter and in other languages. All rows are here, whichever way they came out. [bench/external](../bench/external/README.md) has the programs, the versions and the commands to measure them on your own machine.

## Conditions

- One x86-64 machine, one pinned core. The aarch64 build passes the tests, but **no aarch64 time has been measured**, and its loop is compiled in another way (see the end).
- Warm: each program does its work twice in one process, and the second time counts. Starting and compiling are not in it.
- No work limit. With one, most programs take a few percent longer; [a table is below](#with-a-work-limit).
- The other languages' programs are plain ports, not tuned by anyone who knows those languages well.
- "Otter" is built with the compiler flags of this repository, "no flags" without them, as a host gets it that does not copy them ([embedding.md](embedding.md#8-moving-to-the-register-vm-december-2026)).
- Otter is the `otter` command, which keeps a second thread for signals. In a host with one thread, programs that make many texts and tables are 5 to 13 % faster: glibc's allocator takes locks once a process has two. Found by giving a small host an idle thread, which made up all of the difference.
- All columns but the last are interpreters. LuaJIT appears twice: with its compiler off, and native. The native column shows what compiling at run time is worth.

A column on the right names the interpreters that are more than 3 % ahead of Otter, and by how much.

## All programs

Milliseconds, less is better.

<!-- all -->
<!-- end all -->

## Where Otter is behind, and why

- **A list of records walked.** The list's type is "a sequence of anything", so each field is found by its name at each read: about 60 % of the time goes into asking a record for its keys and searching them. Lua keeps a hash per key text and finds the field in one step. This is the first thing on the [list of what comes next](current-state.md#what-comes-next). A list whose type says what its records are does not have this cost.
- **Words counted.** Two searches among some thirteen keys for each word, and a new text for each lower-case one. Lua and Python keep each text's hash, so a lookup seldom compares letters.
- **A record copied, then changed.** Records are values. Here the old one is kept each round, so the first change copies it: an allocation, five counted references and a release. The other languages share a mutable record, and the port copies by hand, field by field.
- **Keys made as text and looked up**, against LuaJIT's interpreter, and Luau on one row. They intern texts, so a text made again is found by its address.
- **A record in a record, made anew**, against Luau, whose tables are made from a template and freed later. Otter counts references and frees at once.
- **Recursion that builds text and a record of five fields** are close to LuaJIT's interpreter, either side of it.
- **Arithmetic against wasmi.** Its numbers are untyped 8-byte registers and its input was optimized by LLVM. Otter's values carry their kind, and it is checked.
- **Text against Python.** `str.join`, `split` and `replace` are C.

## With a work limit

A host can bound a run's work, time and cancellation. Then the VM counts, a straight line of instructions at a time.

<!-- limit -->
<!-- end limit -->

## Beside Shards 1.x: many instances, long chains

Otter was begun because Shards 1.x composes a wire again for each instance. What these show is where that pays and where it does not.

<!-- shards -->
<!-- end shards -->

## What these numbers do not say

- They are small programs. None is an application, and none waits for a network or a disk.
- Memory, start-up and the time to compile are not in the tables. A script of a few hundred lines compiles in milliseconds; there is no comparison with others.
- Times move by a few percent with where the compiler puts the code. Differences under 3 % are not called either way.
- On x86-64 each of the VM's instructions ends in a jump of its own, 187 of them in the loop. On aarch64 the compiler makes one shared jump in spite of the flags (looked at in a cross build; instruction counts are gated there, times are not). Expect other ratios on such a machine, and measure.
