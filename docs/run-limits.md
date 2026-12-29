# Limits of a run

2026-12-29, branch `run-limits`. A host that runs a program it did not write can already limit its work (`Budget`: fuel, a deadline, cancellation). This adds a limit on its values, and mends what stood in the way: recursion on a mesh that did not compile the wire, compiling that grew without a bound in a few cases, and `Maybe`, which caught what no program may catch.

It is not bounded compiling ([bounded-compiling.md](bounded-compiling.md)): a source nobody trusts can still take seconds and hundreds of megabytes to compile. It is the piece that document puts after its commits 1 to 8 (§8, 4), done first.

## 1. Bars

Written before any code.

- **L1. Nothing without a limit.** No gated instruction count of `bench/instructions` rises, on x86-64 or aarch64, nor its allocations or bytes; what does is reported and needs the maintainer's word. No program of `bench/external` is slower by more than the noise (3 %) in the median of nine rounds.
- **L2. The bound holds.** With a fuel limit of F units and a value limit of V bytes, what a run holds above what it was given stays under a stated multiple of F, whatever the program: counted by the allocator, over programs written against it and generated ones.
- **L3. Nothing slips by.** An instruction or a shard that nobody has looked at is refused under a value limit, not run. The compiler asks for the decision on a new instruction; a new shard is refused by not being on a list.
- **L4. The same results.** Generated programs that stay within the limits give the same values, failures and mesh with a value limit as without, on the flat stack, on frames and instruction by instruction.
- **L5. Work by size.** Under a value limit an operation pays for the size of what it reads, copies or makes, before it does so.
- **L6. No way out.** Out of fuel, over the value limit, past the deadline or cancelled, a run ends: no shard, a host's included, catches that.
- **L7. The device.** The ESP32 suites pass on all three chips with the least free heap no lower than now by more than 0.5 KB.
- The cost of a value limit beside a work limit alone is reported, median and worst; it has no bar.

Added the same day, when the first version was measured, for a host whose scripts take records and give records:

- **L8. Cheap enough to have on.** Beside a work limit alone, a value limit costs at most twice the time on the worst of the 31 programs of `bench/external`, and 6 % in the middle.

## 2. What counts, and what is refused

`Budget { fuel, .. }.start().limit_values(bytes)`, passed to every `Mesh::tick_budgeted` of the run. For a tool: `CallOptions { fuel, value_bytes, .. }`. An evaluation, `#( )`, has always run so; the same meter does both.

Under a value limit, whatever makes, grows, copies, compares or prints a value asks the meter first. `Meter::allocate`: within the limit, and a unit for each byte. `traverse`: what is compared or printed is measured, up to the limit and no further than the fuel left pays for, and costs a unit for 16 bytes. `nest`: what goes into a sequence or a table nests at most 64 levels, and costs a unit for each element in it.

**The VM's instructions** (`vm::code::audit`; the compiler asks for a new one):

| | Instructions |
|---|---|
| Fixed: nothing to count | numbers, jumps, loops; copies, moves and loans, which count a reference; a field of a record; calls and returns, but for the stack and the slots below |
| Nothing to count if the value nests nothing and nothing else holds the record: nothing is allocated, copied or looked at by its size | `SetSlot` |
| Counted before it is done | `Make`, `SetKey`, `Push`, `Append`, `Text`, `ToText`, `Count`, `Leaf`, `Generic` (a rebuilt table, a lenient path), `SetSlot` otherwise, and `Equal`, `JumpEqual`, `Assert`, `ToInt`, `ToFloat`, `Expect` when what they find owns storage |
| Counted when the key is 16 bytes or longer | `Take`, `TakeLent` |

Counting in full is a walk over each value (`vm::slow`). In the simple cases it comes to a sum of a few sizes, and `vm::counted` works that out: when no value nests others, nothing else holds what is changed, everything is within the value limit, and the fuel at hand pays for it. Anything else, a limit about to be reached above all, goes the full way. Tests hold the two to the same results and the same fuel (`RunBudget::count_in_full`).

Builds with output checks stop if the loop does one that counts and has not paid. The flow's own instructions have a second such list (`Op::audited`); one that says no is refused.

**Beside instructions:** the flat stack where it grows past the 2 KB it starts with, a frame of the engine's that a call site keeps, paid for before it is built, and a unit for 16 slots a call lets go of.

**The shards**, by identity and version (`compose_time::SAFE` and `COUNTED`):

| | |
|---|---|
| Run | all that `#( )` may use; `Return`, `Stop`, `Keep`, `Once`, `Pause`, `Time.*`; `Maybe` when `silent`; the `String.*` shards, `Slice`, `Bytes.Join`, base64, LEB128, `ToJson`, `FromJson`, `Sort`, `Fail`, `IsInt` and its kin |
| Refused | `Log` and `Msg` (what the host keeps of them), `Maybe` that is not `silent` (its log), `Spawn`, `Wait` and handles, `Remove`, `Date.*`, `Probe` |
| Refused | every shard of another crate or a host: files, HTTP, SQL, processes, `Regex.*`, `Hash.*` |

A wire that reaches a refused one, through any function, ends with `uncounted-shard` before it runs. It is looked at once for a wire and a revision of the mesh, so also after a reload. `Analysis::uncounted_shard` says it beforehand.

**JSON.** One writer measures and writes, so the size is exact, escapes and brackets included. What a tool returns is held to the limit as it is written out: JSON, or, for what has no JSON form, the text that stands in for it. Reading pays for each part of a text before it is unescaped, and nests no deeper than 64 levels.

**Failures.** A program may catch failures in a loop, so one holds little and leaves nothing: a message shows at most 200 characters of a text or a value, and the type of a value is written from the value, where a type used to be made that stays for the life of the process. `Fail` says all the program gives it, and pays for it. A message that becomes a value (`error: true`) is paid for as one.

**Found on the way**, at compile time as well: looking up a long key cost nothing; nor did a `Get` with a default whose type has to look at every element, a map over a table with long keys, or `IndexOf` of a run beyond reading it once. At run time a sequence or table something else held was copied at the price of one entry.

## 3. The bound

With F units of fuel and a value limit of V bytes, a run holds at most **4 F + 2 V + 64 KiB** above what it was given: bytes as they are asked of the allocator, which adds its own. Not all of what is held is counted one for one: a growing sequence has its old storage and the new at once, and a short one room for four.

The most seen: 1.4 bytes for a unit in the programs written against it, 1.0 in 200,000 generated ones.

So the sum over all a run holds needs no limit of its own: each byte costs fuel when it is made, and none is given back. That makes it a bound on what is *made*. A long run that makes and drops many values runs out of fuel though it never holds much. To bound what is held alone, each release would have to be counted: a value would need to know its meter, in the code that drops it, which every program runs. Not done.

What the bound does not hold:

- **Without fuel** there is none for the sum, only for each value.
- **Between runs.** Mesh variables and `Keep` slots stay when a budget is done. A host that starts a new one for each tick bounds each tick.
- **A sequence the host gave** that grows in place: its new room is as large again, for the price of what is added. One a program made was paid for whole.
- **A value inside others** is limited by what is allocated for it at a time, not by all it holds: a list of ten texts at the limit is no value over it. Compared, printed or returned by a tool it is measured whole. A host that writes out a wire's result itself should ask `json::length` or `compose_time::text_length` first: a small value that shares its parts can print as gigabytes.
- **The program itself**: its code and, on its first run, the VM's translation of it.

How much fuel a program spends under a value limit depends on how its calls run, on the flat stack or on frames, and on who else holds what it changes. For one program, input and mesh it is always the same.

## 4. Results

Measured on an i9-14900KF against 6d73e6a.

- **L1: met by the counts, missed by the clock on two programs of 31.** No count of instructions, allocations or bytes rises on x86-64 (Cachegrind) or aarch64 (QEMU); `reload` falls by 0.7 % and six allocations, since a mesh keeps one table of functions where it had copies. The times of `bench/external` have a middle ratio of 1.00 in two sessions of 15 rounds. Over the 3 %: `b6_pure_dict_access` by 8 and 10 %, `f2_filter_table` by 10 % both times. Neither does more: `b6` runs 1 % fewer instructions, `f2` 0.1 % more. `b6` depends on where code is placed: built with 1, 4 and 32 codegen units it is at 0.96, 1.05 and 1.00. `f2` depends on where its values are on the heap: with 0 to 34 unused functions put before the program it is at 0.96 to 1.13, 0.99 in the middle.
- **L2: met**, §3.
- **L3: met.** 102 faults were planted, among them a charge left out of each kind of operation, one too low, and an instruction done by the loop that has to count: each is caught by a test. Some were not at first, since a bound on memory does not show work that leaves nothing behind, and generated programs do not write everything; the tests of L5 and `the_loop_counts_as_in_full` came of that.
- **L4: met.** 200,000 generated programs, half of them built without the compiler flags: with and without a value limit the same value, failure and mesh, each on the flat stack, on frames and as literal code. 200,000 more of the older test, which has no value limit.
- **L5: met** for what §2 counts: `an_operation_is_paid_for_by_its_size` holds some 25 operations to it, and `every_counted_shard_counts` gives each shard of the catalog that may run small and large values, with whatever its parameters declare: one byte less than it makes has to stop it.
- **L6: met.** Tried at each of the first 200 units with nine ways to catch it, with a value limit on as well for the seven that may run under one, and with values too large made, grown, compared and printed. Before, a `Maybe` caught that the fuel was out. The next step ended the run all the same, but if there was none, the run completed.
- **L7: met.** The suites pass on all three chips in CI. Least free heap before all this and with its first version: 6,292 and 6,324 bytes on the ESP32, 102,028 and 102,092 on the S3, 38,172 and 38,188 on the C3; with the last, 6,244, 102,108 and 38,300. A device stores no size for its types, and a mesh has one table of functions where it had copies. The firmware with the suites grows by some 66 KB of flash (2.7 %): 2,418,816 to 2,484,752 bytes on the ESP32.

- **L8: met.** Beside a work limit alone the worst is 1.48 times (`e4_nested_record`) and the middle 1.00, the same in six sessions within 0.07.

What limits cost, over the 31 programs of `bench/external`, medians of nine rounds:

| | Middle | Most |
|---|---:|---:|
| a work limit, beside none | 1.14 | 1.78 (`c4_text_tree`) |
| a value limit too, beside a work limit | 1.00 | 1.48 (`e4_nested_record`), then 1.28 (`e8_accounts`), 1.11, 1.10, 1.08 |
| both, beside none | 1.16 | 1.47 (`e4_nested_record`) |

As first written, with every count in full, `d5_record_five` took 8 to 10 times as long as with a work limit alone, and `b6_pure_dict_access` 4 to 5. What is left is in records inside records: a value that nests others is walked each time it is put into one.

Memory safety: Miri under Stacked and Tree Borrows, on the tests of the VM, the values, the meter, JSON and the shards, on 14 tests of the flat stack and of limits, and on 240 generated programs under each. Clean.

**Accepted.** On 2026-12-29 the maintainer accepted, with the measured numbers, what hot-asm shows against 6d73e6a on aarch64-apple-darwin, and its baseline is refreshed: the loop without a limit 2,267 to 2,268 instructions, with one 2,056 to 2,164, its careful form 1,662 to 1,757, the way for everything else (`slow`) 1,812 to 2,028; starting a run falls from 145 to 137. He accepted on the ESP32 the 66 KB of flash and, on the classic chip, 48 bytes less heap free at the least. No other baseline is refreshed.

Two reviews of the first version found what its own tests had not: a tool's output was measured raw and written escaped, six times as large; `ToLEB128` was not counted; a value of the host's was measured without a look at the fuel; `FromJson` unescaped first and paid after. All are mended and tested.

## 5. Open

- A way for a host to say that a shard of its own counts.
- Records inside records under a value limit: each is walked again whenever it goes into another. It could be told once how deep it nests.
