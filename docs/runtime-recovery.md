# Runtime recovery: calls, records, conversions, saved waits, bounded compiling

> The working record of the register VM, from its bars to its results, kept as it was written: a missed bar stays. For how the runtime works now read [architecture.md](architecture.md); for times that are current, [benchmarks.md](benchmarks.md). Commit hashes here are those of the development branches, which are not all in `main`'s history.

Started 2026-12-27 on branch `runtime-speed`. Written before any engine change. Bars are never moved: a missed one stays on record here with its number, and what to do about it is the maintainer's decision.

## 1. Why

Otter was gated against its own previous build, never against Shards 1.x or other interpreters on ordinary programs. `bench/external/` is now the permanent outside reference. Warm medians in ms, one core of an i9-14900KF, before any change (`bench/external/results/2026-12-27-before.json`):

| Program | Otter | Shards 1.x | Lua 5.5 | Python |
|---|---:|---:|---:|---:|
| b1 Fibonacci 30 | 2118 | (no recursion) | 24.8 | 43.0 |
| b2 10,000 keys by name | impossible | 7.27 | 2.26 | 1.83 |
| b3 text | 0.492 | 0.230 | 0.560 | 0.127 |
| b4 record fields with conversions | 9.45 | 0.795 | 1.55 | 1.19 |
| b5 conversions | 1.83 | 0.665 | 1.31 | 0.846 |
| b6 record fields | 6.54 | 0.233 | 0.400 | 0.511 |
| b7 arithmetic | 15.8 | 19.3 | 8.60 | 59.7 |
| c1 a million plain calls | 17.8 | | 12.3 | 30.4 |
| c2 mutual recursion | 551 | | 10.5 | 14.2 |
| c3 tak, three arguments | 59.2 | | 0.657 | 1.03 |
| c4 recursion with text | 70.2 | | 1.99 | 2.34 |
| c5 recursion over a list | 73.2 | | 1.28 | 2.34 |

## 2. Bars

All on the programs above as committed. A program may be rewritten only to use a new language feature that Shards 1.x's version of it uses too (setting a field, adding a key), never to avoid the slow operation.

| Gate | Bar |
|---|---|
| R1 calls | b1, c2, c3, c4, c5 each at most 1.5 × Lua 5.5's time |
| R1a | no heap allocation per call once warm (b1, c2, c3; counting allocator) |
| R1b | runaway recursion ends in the `recursion-limit` diagnostic, on a 256 KiB native stack, with the limit set to 100,000 |
| R1c | the new path and the engine's frames give the same value, error and fuel on generated programs (at least 100,000), which include calls, branches, loops, failures and mutual recursion |
| R2 records | b4 and b6 at most 1.2 × Shards 1.x's time |
| R2a | b2 can be written, and takes at most 1.2 × Shards 1.x's time |
| R2b | a shared record is never changed through another name (aliasing programs, generated) |
| R3 conversions | b3 and b5 at most 1.2 × Shards 1.x's time |
| R4 saved waits | §4 |
| R5 compiling | any source of at most 64 KiB is compiled or refused within 1 s and 64 MiB, on the hostile set and on generated programs |
| R6 nothing lost | `bench/instructions` and `bench/compose` do not rise on any existing workload; b7 and c1 do not get slower; all tests pass natively, on wasm and with small stacks |
| R7 with a budget | the same programs under a fuel budget are reported beside the plain numbers |

Every check has a control that must fail (the old build, or a planted mistake).

## 3. Calls

**Cause.** A recursive call site resolves through its group's pinned table (`CallTarget::Lazy`) and is a `Fallback` for the VM. Each call therefore leaves the VM, builds a frame tree (`Engine::build`: a `Frame`, a `Vec` of states, a boxed continuation per call site, boxed `Invocation`, locals) and frees it (`cleanup_tree`). In a profile of Fibonacci those two are 40 % of the time and the VM loop is 3 %.

**Change.** Code that cannot suspend calls inside the VM, on a stack of plain values the engine keeps and reuses.

1. *What qualifies.* A stateless function without flow parameters whose code is straight-line VM code, where a recursive call site now counts as VM code (`Op::CallGroup`). The body of a recursive callee is not known when its caller is composed, so qualification of a group is decided when the group is *linked*: every body reachable through recursive sites, resolved in one function table, must qualify. If one does not, the whole group runs on engine frames as today. Nothing is ever converted between the two halfway.
2. *Linking.* For an entry body and a table: a list of bodies and, per body, the index of each recursive site's target. Kept beside the mesh's table and dropped with it, shared by all instances, so a call is an index and not a lookup. A group stays pinned to one table for the whole outermost call (golden path §11) because the link belongs to one table.
3. *The stack.* `Vec<Var>` for locals and a `Vec` of activations (return address, code, locals' base, body). A call moves the accumulator into the run's own scratch, reads the arguments from the caller's slots into the callee's new slots, and changes the run's code, index and frame descriptor. A return moves the accumulator into the scratch, unsets the callee's slots and restores the caller's. The stack grows between instructions only, when no pointer into it is live; bases are kept as offsets and pointers derived again after every switch.
4. *The hot loop.* A switch happens in the out-of-line slow tier, and a return where the loop already ends. No hot operation gains an instruction.
5. *Limits.* Depth is counted against `max_call_depth` with the same diagnostic. Native stack use does not depend on the depth of recursion.
6. *Failure.* An error unsets every flat slot down to the outermost call and leaves as the segment's failure, as a nested VM call's does today.
7. *Budgets.* A metered run charges what the engine path charges for the same program, so fuel does not depend on the path. A run that locates a failure (`meter.locating`) stays on engine frames, which record where it passed.

**Known limit after this step:** a leaf shard without a VM form still disqualifies its group (c4). The next step gives stateless leaves that cannot suspend one generic VM instruction instead of a form each.

## 4. Saved waits

A suspended instance can be written as bytes, the process ended, and the instance resumed from the bytes, in the same or another process.

**It constrains §3 in one way:** a flat activation must never be live while an instance is suspended. That holds by construction, since a flat call runs only code that cannot suspend and the flat stack is empty whenever a VM segment ends. So a saved instance is engine frames only, and they are already almost data.

*What is saved:* a format version; the digest of the program and the wire's name; the loop iteration; locals and `Keep` slots by value; and for each live frame its place (root, child flow k of node n, body of the call at node n, block), program counter, value, call depth, function key, and each composite's phase and flags. Places are written as paths from the wire's root through node numbers, valid only for the same compiled program.

*What changes:* a leaf or custom composite with state declares how to save and load it, or saving is refused with its name. Timers save the time *remaining on a clock the host supplies*, never a machine `Instant`. Host objects refuse unless their kind declares a stable name.

*Bars:*

| Gate | Bar |
|---|---|
| W1 | generated programs with waits: suspended at every wait, saved, loaded in a new process, same final state, output and effects order as without |
| W2 | a host that keeps the saved bytes and the effects before them in one commit sees each effect once, killed at every point |
| W3 | a wait on the host's clock survives a restart, a pause of that clock and a change of its rate |
| W4 | bytes for another program version are refused with a reason; nothing is guessed |
| W5 | saving and loading are bounded by a size the host gives |
| W6 | damaged and forged bytes (a million) are refused or load as a valid instance; no panic, no reading outside a frame |
| W7 | saved on x86-64, resumed on aarch64, and back |

W2 needs a host with commits; here it is tested with a small one in the test itself.

## 5. Records

`Update` takes an optional key: `x | Update(s "a")`, as Shards 1.x writes it. On a fixed table a literal key is resolved to its slot when composing and its type checked there. The slot is written in place when the record is uniquely owned, and on a copy when it is shared, so records stay values. On an open table a new key is inserted. A large open table needs storage where inserting does not move every later key; key order when iterating stays sorted, as documented.

## 6. Reviews

Independent reviewers get this document, a commit and the commands, without the author's conclusions: the design and §3's code (Astra), measurements of calls (Neon), records (Astra), saved waits (Fable), hostile source, and the whole at the end (fresh Astra and Neon). Records are in `.agent-handoffs/`.

## 7. Round two (branch `runtime-speed-2`, 2026-12-27)

Written before any engine change of round two. §2's bars stand; these are added. Times are warm medians of `bench/external/run.py` and of the same programs under `Mesh::tick_budgeted`, on one core of the i9-14900KF, one measurement at a time.

| Gate | Bar |
|---|---|
| T1 calls and arithmetic | b1, b7, c1, c2, c3, c5, a float Fibonacci, a deep recursive sum: each faster than Lua 5.5, **with** a work limit |
| T2 records, conversions, text | b3, b4, b5, b6 as committed, and b2 with a key added by name, each faster than Shards 1.x, with a work limit |
| T3 the limit's cost | under 10 % of the same program's time without one; fuel is the same on both ways a call can run, at every cutoff |
| T4 one interpreter | the VM's instructions run in one loop, on frames and on the flat stack, with and without a limit |
| T5 nothing lost | as R6, against 06a1999, on x86-64 and aarch64 |
| T6 size | lines added since 06a1999 reported beside the times |

Stretch, reported and not promised: interpreted wasmi 2.x.

**Changed during the round, 2026-12-27, by the maintainer** (after the engine first ran, before any final measurement). What ranks is the time *without* a work limit, because Otter is a language first and a host's limits second. So T1 and T2 are read without a limit; the same programs with one are reported beside them. A run without a limit must carry nothing of the metering: no count, branch, state or register, shown from the assembly of the loop. T3's 10 % becomes a wish; its second half, that fuel is exact at every cutoff, stays a bar. Where a choice trades one for the other, the plain run wins. The bars as first written stay above.

### 7.1 What bounds an interpreter for these programs

Measured before choosing (hand-assembled code for four programs, best of 15, ms; throwaway, not in the repository). "Fuel" charges a counter at taken jumps and calls.

| Variant | Fibonacci 30 | float Fibonacci 27 | mutual recursion | arithmetic loop |
|---|---:|---:|---:|---:|
| round one's loop (48-byte instructions, accumulator, 32-byte values) | 29.1 | (3.9 at its own size) | 55.2 | 12.8 |
| 16-byte register instructions, 8-byte untagged slots | 9.4 | 1.5 | 3.6 | 4.9 |
| the same, fuel | 8.8 | 1.9 | 4.1 | 5.6 |
| 16-byte register instructions, today's 32-byte `Var` slots, tags trusted | 8.4 | 1.6 | 3.6 | 5.0 |
| the same, fuel | 9.2 | 1.9 | 4.1 | 5.6 |
| the same, tags checked at each read | 8.5 | 2.0 | 3.7 | 5.5 |
| the same, fuel | 9.1 | 2.2 | 4.0 | 6.9 |
| tags checked, handlers chained by tail calls | 8.6 | | 3.8 | 5.8 |
| the same, fuel | 8.8 | | 4.0 | 5.5 |

What follows from it:

- What costs is the accumulator, the instruction's size and the work of a call, not the width of a slot. Untagged slots gain nothing here, and would need a second kind of frame and conversions at every boundary with the engine. So slots stay `Var`, and one loop can run on the engine's frames and on the flat stack.
- Checking tags costs 0 to 25 %. The check stays: a type compose got wrong is then a slow path and never a misread value, and a type compose could not prove needs no other engine. Compose's types choose the instruction; they are not trusted for memory safety.
- Tail calls gain nothing on this processor. They are also not guaranteed on the pinned stable toolchain (an unoptimized build, wasm and the ESP32 would grow the native stack), so the loop stays a `match`.
- A value written as a tag byte and a payload and read back at once as 16 bytes stalls the store buffer: returning a result that way made Fibonacci 11.8 instead of 8.4. Numbers are therefore copied by kind, not by width.

### 7.2 What was built

Compose's instructions (`inline.rs`) stay as they are written down, checked, shown and counted: they are the unit of fuel. They are no longer run. When a flow first runs, `vm/code.rs` translates it into 16-byte register instructions, and one loop, `vm::execute`, runs those on an engine frame and on the flat stack of calls (`vm/stack.rs`).

*Translating.* The accumulator goes away: the translator knows at each point where its value lies (a slot, a mesh slot, a constant, the frame's last slot), so a load is no instruction, an operation writes where the next instruction would have put the value, and a value nobody reads again is moved, not copied. A comparison and its jump are one instruction, a loop tests at its end, `String.Format` and `String.Join` write their text without making the sequence, and `{a: x b: s.b c: s.c} | Update(s)` writes the one entry that changes. An entry read only by the next instruction is lent, without counting a reference.

*Calls.* All code calls from one mesh can reach is one `Image` (`stackless/flat.rs`): a call is a relative jump, a push of two words, and a new base address. A recursive call site resolves once per table, so a group keeps running the version it started in.

*Dispatch.* The loop is a `match`, compiled so that every instruction ends in its own jump to the next. LLVM gives up on that for a loop of this many cases unless told otherwise, hence the two `tail-dup` limits in `.cargo/config.toml` (the arithmetic loop: 8.9 ms without, 5.5 with). A host building the crate elsewhere gets the speed only with the flags; the crate's build script warns when they are missing.

*Without a limit* the loop is compiled with `METERED = false`. In the x86-64 build an Int multiplication is eleven instructions (load two offsets, test two tags, multiply, test for overflow, write tag and payload) and five to go to the next. Nothing in that copy of the loop reads the instruction's `fuel` field; the metered copy has its own reads of it, and its own register for what is left. `python3 scripts/hot-asm.py` prints both copies' counts.

*What did not work, or was not worth it*

- 8-byte untagged slots, tail calls, trusting the types: §7.1.
- Lending entries to their one reader made the record programs faster, but Fibonacci, which has no entries, went from 9.2 to 10.4 ms in the same step. Probably where the compiler then placed the loop's blocks; not established. Kept, since records matter more.

*Tables.* A table with keys of its own (an open table) was kept in sorted runs of at most 128 entries, so adding a key moved few others and iterating stayed in key order (since §8.2: a hash index). `value | Update(t key)` sets an entry, by a literal key on a fixed table and by any key on an open one, which `{} | Var(t)` declares (syntax from Gemini's entry, fa6c6a6).

### 7.3 How fuel is charged

One unit an instruction of the flow, whatever the register code makes of it, plus what an operation charges for the size of what it makes.

- `At` says, for each register instruction, how many units are spent once it ran (`lead`) and how many remain to the end of its straight line (`tail`). A line is paid for when it is entered, by the jump, call or return that enters it (`Ins::fuel`: the difference between the two lines). So only those look at the counter.
- When the counter goes below zero, `refuel` asks the meter: the time to look at the clock and at a cancellation (every portion), or the end. Near the end the third copy of the loop (`CAREFUL`) looks before every instruction and stops at the exact unit.
- A run-time limit counts work, not sizes: records, texts and comparisons are charged by size only in a compose-time evaluation (`Vm::sized`), so under a run-time limit they take the same way as without one. What does charge (a push, a new key, some shards) puts the meter right first, charges, and takes it off the counter (`metered`). A bulk charge past the limit or past a portion is checked as a step is: out of fuel, cancelled or late, never a compose error (from Astra's entry, 4e7b450). While running, a push or a new key costs what is added, whoever else holds the value, so fuel does not depend on who shares what.
- **The oracle.** `Mesh::set_literal_code` translates instruction by instruction, with none of the shortcuts, so that charging it is trivially one by one. The generated programs of `otter-lang/tests/flat.rs` run on flat calls, on engine frames and as literal code, and must agree on value, failure, state of the mesh and fuel, for no limit and for cutoffs over the whole range.

Round one's one-unit-an-instruction edit of a test limit (3 to 1) is undone.

### 7.4 Results

Commit 3c01901, i9-14900KF, one core, medians of 11 warm runs in ms, 2026-12-27 (`bench/external/results/2026-12-27-registers.json` for the plain column, `-registers-limit.txt` for the limit; load average 5 to 9 from other work on the machine). h1 to h5 are the judge's programs of round one.

| Program | Otter | with a limit | Lua 5.5 | Shards 1.x |
|---|---:|---:|---:|---:|
| b1 Fibonacci 30 | 10.18 | 11.37 | 25.8 | |
| b2 10,000 keys by name | 3.41 | 4.56 | 2.27 | 6.50 |
| b3 text | 0.200 | 0.210 | 0.561 | 0.230 |
| b4 record fields with conversions | 0.711 | 0.749 | 1.55 | 0.805 |
| b5 conversions | 0.362 | 0.411 | 1.31 | 0.658 |
| b6 record fields | 0.189 | 0.192 | 0.400 | 0.230 |
| b7 arithmetic | 5.55 | 5.54 | 8.61 | 19.4 |
| c1 plain calls | 3.48 | 3.62 | 12.4 | |
| c2 mutual recursion | 4.33 | 4.45 | 10.5 | |
| c3 tak | 0.298 | 0.349 | 0.659 | |
| c4 recursion with text | 1.53 | 1.79 | 2.00 | |
| c5 recursion over a list | 1.26 | 1.43 | 1.29 | |
| h1 mutual recursion | 17.1 | 17.7 | 41.9 | |
| h2 float Fibonacci | 1.05 | 1.21 | 2.37 | |
| h3 deep sum | 14.3 | 14.0 | 28.5 | |
| h4 shallow calls | 1.76 | 1.78 | 9.04 | |
| h5 five-field record | 0.251 | 0.256 | 0.293 | |

Bars:

- **T1** met without a limit; c5 by 2 %, which is within what a run varies. With a limit, as first written, c5 misses (1.43 against 1.29).
- **T2** met, with and without a limit.
- **T3** the limit costs under 10 % on nine of the seventeen programs. It costs more on b1 (12 %), b2 (34 %), b3 (14 %), b5 (12 %), c3 (18 %), c4 (16 %), c5 (19 %) and h2 (16 %): a wish since the change above, not met. Fuel is exact at every cutoff tried.
- **T4** met.
- **T5** missed in small amounts against 06a1999. `reload` allocates 0.21 % more bytes on both architectures. `service/lookup` runs 0.80 % more instructions on aarch64. In `bench/compose` eight workloads allocate more bytes, by 0.2 to 9.2 % (most: `match-cases-flat`), with no more allocations; its own check allows that. Nothing else rises. No baseline was refreshed, so the exact gates in CI report the improvements as differences too, and hot-asm needs a Mac.
- **T6** 10,973 lines added and 2,651 removed; in `crates`, 8,783 and 2,636.

Own variants of the programs (35, other shapes and types, not in the repository): most are faster than Lua. Slower: counting words in a table (1.6 times Lua's time), a `Match` on texts called over a list of records (1.7), a record function that changes its argument (1.2), a table of rows (1.2), `String.Split` (1.1).

**Checks.** Generated programs: 110,000 on this commit, each as flat calls, on frames and as literal code. 15,293 programs gave the results of 06a1999; 13 more ran out of fuel in only one of the two at the limit used, and agree with a higher one, so fuel is not the same as then in every program. Planted faults: 37; 36 caught, ten of them only after a test was added (run just before the last two changes to `vm/mod.rs`). The last, not clearing the image at a reload, changes no result as far as we can tell, since a new table already makes every site look again: it only frees memory. Miri (nightly): the VM's and the values' tests, the flat tests, and 148 generated programs, 100 of them on this commit. Its last run found a pointer that could not legally reach back to the start of a loop, after earlier runs had passed. Those had tried fewer programs than their settings said: `cargo miri` keeps the environment of the build, so build without `FLAT_SEEDS` and set it only to run.

## 8. Joining the two best branches (branch `integration`)

This engine (f9e0625) is the base; the donor is Gemini's entry (dc86d09), taken for its ideas and data structures, not for its interpreter: there is one engine and no second tier. It goes in pieces.

### 8.1 Piece 1: records, conversions, text, arithmetic, adding keys

Written 2026-12-28, after measuring the two branches and before any change to the engine. Warm medians in ms, both measured side by side in one session. The rows are b2 to b7 and c2 of `bench/external`, and the judge's disclosed h1 (mutual recursion), h3 (deep sum), h4 (shallow calls) and h5 (five-field record).

| Gate | Bar |
|---|---|
| P1 | every row at most 1.05 × the faster of f9e0625 and dc86d09 |
| P2 | adding keys and looking them up (b2, and `keys_*` of `bench/external/variants.py` at 10, 100, 10,000 and 200,000 keys, ascending, descending and scattered) faster than Lua 5.5 |
| P3 | no program of `bench/external` or of `variants.py` slower than f9e0625 by more than 3 % |
| P4 | P1 to P3 also without the llvm flags of `.cargo/config.toml` |
| P5 | iteration in key order; no result depends on a hash seed; keys chosen by an attacker cost at most a constant factor; small records no slower and no larger |
| P6 | fuel exact at every cutoff on generated programs that include everything new; the results of 06a1999 on programs valid there |

`python3 bench/external/variants.py --run --cpu N before=PATH after=PATH` times the variants.

### 8.2 What was taken, and what was not

Why the donor was faster, row by row, found by profiling both on one program:

| Row | Cause | What was done here |
|---|---|---|
| arithmetic | an Int went through memory between two instructions | the last Int is also in a register of the loop; the instruction after it that reads it has a form that takes it from there (`code::chain`) |
| mutual recursion, deep sum | `n - 1` and its call were one instruction; calls in the last place were jumps | `AddIntICall`; a return passes by callers that only return its value (`TAIL`). The activations stay, so depth and its limit are as before |
| shallow calls | the loop counter was not checked at each round | `LoopBackInt`, where the translator shows that the counter is an Int |
| conversions, text | texts written in two digits a time, read without the standard parser, split into a sequence of known size | the same, and a new text goes into the storage of the one it replaces when nothing else holds that and it is as long |
| records | an entry was read as 16 bytes just after 8 had been written (§7.1's stall); texts were counted in and out | copies by kind; a record takes a text nobody else reads, and lends the one a conversion reads |

Adding keys: an open table past 16 keys has a hash index over a list in the order the keys came. The key order is worked out when something asks for it, and what was sorted before is merged with what came since. The donor's `HashMap` with a random seed gave the idea; it kept every key twice, and its fixed cost made it slower than the sorted runs up to 10,000 keys in ascending order. Here the hash is a short one without a seed, so a program does the same work each time. No key may be more than 64 steps from its place: keys made up to collide turn that one table to SipHash with a random seed, once. Neither shows in anything but time.

Not taken: 8-byte untagged registers and the second tier behind them; the buffer that holds a growing text outside its variable (`String.Split` on a text grown in 3,000 steps stays 1.7 times slower than the donor); a register for the last Float (float arithmetic stays 1.25 times slower than the donor); the single allocation of a record with its shape. Tail calls as jumps: the limit on depth would need a count of its own.

*Without the flags* LLVM copies a jump to the end of an instruction only if it has at most 16 targets. After an instruction that makes an Int, `x` says which of fifteen comes next, and a second `match` of sixteen tells them apart there.

*Tried, and not worth it:* folding the first `match` into a minimum instead of a table (LLVM turns it into a branch and stops copying the jump); telling apart where a loop jumps back to in the same way (it stopped copying the inner one: b7 9.3 ms); joining an addition with the loop's jump where every jump is copied anyway (1.61 against 1.46 ms).

*Two mistakes found on the way*, both in when a record may take a text out of a slot: the text was made before a loop and read in it, or had a second name. No generated program had either form. The generator has both now, and finds each within a few hundred seeds.

### 8.3 Results of piece 1

2026-12-28, i9-14900KF, one core, warm medians of 15 runs in ms, all columns in one session; load average 11 to 13 from other work (`bench/external/results/2026-12-28-integration-1.json`, and `-variants.json`, medians of 11).

| Row | f9e0625 | donor | now | Lua 5.5 | Shards 1.x | f9e0625, no flags | donor, no flags | now, no flags |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| adding 10,000 keys, looking up | 3.43 | 3.7 | 1.56 | 2.41 | 7.2 | 3.48 | 3.67 | 1.58 |
| text | 0.202 | 0.166 | 0.168 | 0.496 | 0.23 | 0.204 | 0.167 | 0.171 |
| record fields with conversions | 0.786 | 0.426 | 0.272 | 1.54 | 0.797 | 0.795 | 0.436 | 0.306 |
| conversions | 0.367 | 0.252 | 0.194 | 1.31 | 0.653 | 0.39 | 0.253 | 0.204 |
| record fields | 0.192 | 0.162 | 0.121 | 0.415 | 0.233 | 0.191 | 0.162 | 0.148 |
| arithmetic | 5.57 | 4.2 | 3.62 | 8.79 | 19.3 | 6.53 | 4.12 | 4.25 |
| mutual recursion | 4.19 | 3.62 | 3.46 | 10.8 |  | 4.15 | 3.63 | 3.37 |
| mutual recursion, judge | 16 | 14.2 | 13.5 | 41.4 |  | 15.9 | 14.4 | 12.9 |
| deep sum | 13.2 | 13.1 | 13.5 | 28.4 |  | 12.8 | 13 | 12.7 |
| shallow calls | 1.76 | 1.44 | 1.44 | 9.05 |  | 1.85 | 1.45 | 1.46 |
| five-field record | 0.229 | 0.269 | 0.163 | 0.294 |  | 0.237 | 0.265 | 0.2 |

- **P1** met, with and without the flags.
- **P2** met at every size and order, with and without the flags: 1.3 times at 10 keys, 1.1 to 1.2 at 100, 1.5 (b2) to 2.0 at 10,000, 5 at 200,000.
- **P3** met with the flags. `conv_fractions` read 1.66 in the variants' file, by interference; measured again (25 runs), 0.74.
- **P4** missed by P3 without the flags, on five of 74 programs, measured twice (the second time in brackets): `math_floats` 1.11 (1.10), `math_collatz` 1.11 (1.12), `match_ints` 1.08 (1.08), h2 float Fibonacci 1.06 (1.01), `call_float_sum` 1.03 (1.03). `math_floats` executes 6 % fewer instructions than at f9e0625, and an earlier build of this work with the same count took 18 % fewer cycles: where the compiler puts the code, which the first of the flags is there to fix.
- **P5** met: the key order is tested against a sorted model, colliding keys by a test that makes them.
- **P6** met: 100,000 generated programs with the flags, the same without, 10,000 in a debug build, each at its cutoffs. Of 13,069 programs valid at 06a1999 all gave its values. (On an earlier seed range one of 19,635 ran out of fuel there and not here; it does the same at f9e0625.)

Still slower than Lua: `conv_expect` (3.2 times), counting few words (1.5), a text of a record made again (1.5), recursion with texts (1.5), a text grown and counted (1.4), a `Match` on twelve texts (1.4; on three it is faster), iterating 10 to 100 keys (1.1 to 1.3).

**Checks.** Planted faults: 36, 34 caught. The other two change nothing that can be seen: a loan also marked as owned is given back before anything is released, and a unit of fuel charged to the copy beside its addition is spent at the same places. Miri under Stacked and Tree Borrows: the `vm::`, `var::` and value tests, the flat tests, and 120 generated programs under each, every one in a shard that finished, over three builds: with the output checks, and without them (they do no instruction together with the next) with and without `direct_dispatch`. `bench/instructions` against 06a1999: `reload` allocates 0.21 % more bytes on both architectures and `service/lookup` runs 1.39 % more instructions on aarch64 (0.80 % at f9e0625); nothing else rises. `bench/compose`: the bytes of eight workloads rise as they did at f9e0625, by at most 9.2 %. The wasm build of the core's own unit tests stops at a test that panics on purpose, as at f9e0625.

### 8.4 After the first review

[The review](../.agent-handoffs/reviews/2026-12-28-9220729-astra-vpv5.md) found that `LoopBackInt`, which reads a loop's counter without a look at its tag, rested on more than was checked: a jump into the loop from after its end passed by the test that finds the Int. Compose makes no such code. Measured first, with a checked read: shallow calls 1.55 to 1.93 ms and `math_short` 1.07 to 1.45, with the flags; 1.55 to 1.94 and 1.21 to 1.53 without. So the unchecked read stays, and what it rests on is proved twice. The translator keeps the last instruction something arrives from beside the first, the engine's own arrivals counting as both, and makes a `LoopBackInt` only when all that arrives in the loop comes from the loop. The verifier does not use that: it goes back from each `LoopBackInt` along the register code, and every way has to come to an instruction that looked at the counter before it comes to a place a run may start.

The test of when a record takes a value out of a slot never got to where one is taken. There is one now that looks at the instruction made. Planted faults: nine, all caught.


### 8.5 Adding keys and reading them in order, by turns

Written 2026-12-28, before any change. Since §8.2 the key order of a large open table is worked out when something asks for it, by merging all of it. A program that adds a key, reads in key order, and does so again merges everything each time: 200,000 turns take 3.2 to 3.5 s, and 0.48 s at f9e0625.

| Gate | Bar |
|---|---|
| K1 | keys added to a table until it has 10, 100, 1,000, 20,000 or 200,000, in ascending, descending and scattered order, and after each one the first, the last or one in the middle read, or the count, or (up to 1,000 keys) all of them: no case slower than f9e0625 by more than 3 % |
| K2 | with one ordered read an insertion, no more than n log n in all: shown by counting the work, and by the times |
| K3 | what §8.3 won is kept: b2 at most 1.6 ms |
| K4 | the same results, and fuel exact at every cutoff |
| K5 | fuel reflects the work: what a unit can buy, over any program, grows with the logarithm of the table's size at most, but for the copy of a table something else holds, which is as it was at f9e0625 |

`python3 bench/external/variants.py --run --only '^turns'` times K1.

**What was built.** The order is a tree of places in the list, which counts what is below each child: adding a key to it, and finding the entry at a place, take steps for the logarithm of the size. It keeps eight bytes of each key after what all of them start with, so most comparisons read no key. Keys that came since the last ordered read are merged all together when they are at least one to 32 of those before, and added one by one otherwise; the order is in one piece after a merge, so a table filled first is read as before. A key that comes right after an ordered read goes into the tree at once. A table read by turns while it has at most 128 keys stays a sorted list without an index, as at f9e0625.

**What bounds it.** A merge is paid for by the keys that came since the last one, each of which cost its units; the sorting is done once, in the table itself before it is copied, so copies do not do it again. A test counts the entries hashed, compared, merged and sorted: at most 20 a key with a read after every one to three (300 to 40,000 keys; the tree's comparisons are at most twice the logarithm), at most 41 with a read more seldom, none for reading again. Still so: a single unit can be the one that sorts everything added before it, 200,000 keys at most once; and a copy of a table something else holds is one unit whatever its size, as before (for the limits on run-time values).

**Times**, 2026-12-28, warm medians of 9 in ms, ascending / descending / scattered, with the flags, load average about 8 (`bench/external/results/2026-12-28-turns-variants.json`):

| After each key | Keys | f9e0625 | 9220729 | now |
|---|---:|---:|---:|---:|
| the first | 10 | 1.70 / 1.75 / 1.75 | 1.71 / 1.71 / 1.73 | 1.79 / 1.77 / 1.83 |
| | 100 | 1.79 / 1.88 / 2.10 | 1.82 / 2.52 / 2.58 | 1.77 / 1.87 / 2.09 |
| | 1,000 | 0.86 / 0.91 / 1.07 | 0.72 / 1.35 / 1.44 | 0.75 / 0.90 / 0.92 |
| | 20,000 | 5.13 / 6.43 / 7.48 | 3.79 / 19.0 / 20.1 | 4.03 / 5.11 / 5.17 |
| | 200,000 | 114 / 186 / 192 | 38.5 / 1,305 / 1,463 | 40.6 / 54.0 / 61.6 |
| the last | 200,000 | 331 / 627 / 520 | 24.0 / 1,298 / 1,458 | 23.4 / 40.8 / 50.4 |
| the middle | 200,000 | 216 / 398 / 350 | 24.6 / 1,284 / 1,452 | 23.6 / 39.2 / 46.4 |
| the count | 200,000 | 90.4 / 161 / 163 | 16.7 / 16.0 / 15.8 | 16.6 / 16.1 / 16.3 |
| all | 1,000 | 20.3 / 22.8 / 20.5 | 9.95 / 11.4 / 11.7 | 10.1 / 13.6 / 13.6 |

- **K1** met in 67 of 69 cases. Missed by reading the first of 10 keys: ascending 1.05, scattered 1.05 (4 to 5 ns a turn). Nothing of the order is in use at that size, and what took longer is the call. Built with one codegen unit those are 1.01 and 0.98, and reading the last or the middle of 10 is up to 1.06 instead (0.98 to 1.00 as built): where the compiler puts code, not found further.
- **K2** met: from 20,000 to 200,000 keys a turn goes from 0.26 to 0.31 µs at most.
- **K3** met: b2 1.46 ms.
- **K4** met on what was run: the generated programs of `flat.rs` (its default seeds), and 8,000 more seeds, 525 of them with a table read by turns, whose values, failures and fuel are those of f9e0625, whole and at five cutoffs. The 100,000 seeds, Miri, wasm and `bench/instructions` wait until the machine is free.
- **K5** met, by the count above.

`rec_path` read 1.06 in this session's build of the timing binary and 0.87 in the `otter` binary: placement again. Among 9220729's gains one got smaller: reading all of 1,000 keys after each is 1.2 times slower than there (0.6 of f9e0625).

**Why the variants missed it.** Each filled its table and then read it, or read it once: every one had a phase of adding and a phase of asking, which is just where work put off is work saved. None took turns. The generator did, with at most 36 keys, and compared the ways to run with each other, where all are as slow.

**The same mistake elsewhere in piece 1.** Everything there that is put off or kept was timed by turns with what undoes it (`turns_*` in `variants.py`):

- *Copies.* Keys not yet sorted were sorted again in every copy that was read: 3.6 times f9e0625's time at 100 keys, 4.3 at 1,000. And a copy made to add one key copied an index, or made one, for it: 1.25 times. Both mended: 1.00 and 0.95.
- *A table that got its index and was read in order at once*: 1.4 times. Mended: 0.99.
- *Turning a table into a builder* sorted it anew each time. It takes the order that is there.
- *Storage of texts used again*, with texts of two lengths by turns, or handed between two entries: 0.7 to 0.9 of f9e0625.
- *The index's growth, and the change to a secret hash*: each is paid for by the keys that led to it, and a copy at the point of growing by the copy (0.96).
- *Records something else holds, changed each round* (not from putting anything off): 1.02 to 1.05. Not mended.

**Tests.** Planted faults in the new code: 21, 15 caught, one of them only after its test was added. Of the other six, one was no change at all; two change nothing (the last leaf is always read from its end; a cycle of moves left unfinished is finished by the next); two only cost time (never adding at once, always adding at once); and one took out code that turned out not to be needed, which is gone.

### 8.6 Before landing

2026-12-28. No more work on speed, but for one row of the judge's.

**A table filtered** (now `f2_filter_table` of `bench/external`): 37 long keys added in descending order, then `Filter`. It took 14 to 24 % longer than at 3c01901. Past 16 keys a table got a hash index and kept its entries as they came, and one ordered read had to sort them: more than the index had saved. Up to 48 keys a table is now a sorted list, whatever the order of its keys. Measured with limits of 16, 32, 48 and 64, in ms: 4.49, 3.87, 3.21, 3.23, and 3.59 at 3c01901. Tables of 20 to 90 keys, filled in descending and in scattered order, with an ordered read and without, are at 0.76 to 1.01 of 3c01901. Making a table of 100 keys costs 2 to 5 % more than with 16 (P2 holds: 1.15 to 1.22 times as fast as Lua).

**Where the time goes in the other three**, by sampling; nothing was changed:

- *Words counted* (`f1_word_count`). A word is put in lower case (13 %, and its new text's allocation and release some 10 % more), looked up in a table of 13 keys and set there. The two binary searches are 21 % by themselves, and with what is around them about a third. The keys differ in their first letters, so a comparison is one of eight bytes; there are just four of them each time, twice.
- *A list of records* (`f3_record_list`). `[] | Var(items)` is a sequence of anything, so `item.price` is not a slot known when composing but a search by name at each read. Of the time, 32 % is in asking the registry of shapes for the record's keys, which takes a lock for reading, and 21 % in searching them; the arithmetic is under a fifth. A place that remembered the last shape and its slot would pay for neither.
- *A record kept, then changed* (`f4_record_snapshot`). `r = before` is free, and the first `Update` after it copies the record: 20 % in making the copy, about 10 % in letting the old one go, 11 % in setting the two fields, and much of the rest in counting references to the texts. It is what values cost when both are really kept.

**Gates, on the code of 67b5f65.** 100,000 new seeds with the flags and 100,000 without, 10,000 in a debug build: all agree, 14 million runs cut short among them. The workspace's tests in debug and release, with the flags and without; clippy, `rustls-ring`, docs off, format; wasm: the ten suites of CI and the generated programs. With 256 KiB stacks in a debug build four `lang` tests overflow, the same four as at 06a1999, where the parser and composing recurse; the generated programs need 384 KiB there and 256 in a release build. (§8.3's one was the first of the four: the process ends with it.) 30,000 programs of the older language against 06a1999: 21,770 are valid, and all of them give the same value or failure and the same mesh.

Miri, under Stacked and Tree Borrows: the `var::` and `vm::` tests, the flat tests but the one it cannot run (a hundred thousand calls), and 180 generated programs under each, over three builds (with the output checks; without them with and without `direct_dispatch`). Each test and each four programs were a process of their own: 396, the longest 35 minutes, none stopped by a limit. No undefined behavior, no leak. One shard failed under both models by a condition of the test itself, that more calls run flat than are refused, which four programs need not meet; it is asked of a hundred or more now, and the shard passes.

`bench/instructions` against 06a1999: of 100 workloads none runs more instructions but one, and most run far fewer, by up to 98 %. What rises: `reload` allocates 67,383 bytes, now 67,522 (+0.21 %; aarch64 67,223 to 67,362), and `service/lookup` on aarch64 goes from 2,161 to 2,191 instructions (+1.39 %, measured by CI), on x86-64 from 2,295 to 2,266. `bench/compose`: its check passes; allocations fall or stay, and bytes rise on eight of twelve, most on `match-cases-flat` (+9.2 %) and `bound-flows` (+5.7 %).

One test failed once: `write_after_a_finished_interactive_command_is_not_taken_for_it` of `otter-shell`, a crate this branch does not touch, on a busy machine. 60 runs each of that suite at 06a1999 and here did not repeat it, but another test of it that depends on timing, `write_waits_for_a_command_in_progress`, failed in two of them there and in four here.

**Baselines: accepted.** On 2026-12-28 the maintainer accepted, with the measured numbers, the four rises against 06a1999 that commit 9ea59a3 takes into the baselines: `reload` +139 bytes (+0.21 %, both targets); `service/lookup` on aarch64, 2,161 to 2,191 instructions (+1.39 %); in hot-asm the main loop, 2,267 instructions where `run` was 765; and the engine's step, 1,204 to 1,208, with 5 stack loads fewer and 11 stores more. The same day, for now, he accepted what the VM costs an ESP32: 11 to 12 % more flash (some 240 to 260 KB with the acceptance suites), and the classic chip's thin margin, 6,292 bytes of heap free at the least where it was 6,628 ([esp32.md](esp32.md#memory-of-the-register-vm)).

**On the ESP32** the acceptance suites ran out of memory on the classic chip, in CI: buffers kept for the next use, which are nothing on a desktop, and one large reservation. Mended without a change to other targets; figures in [esp32.md](esp32.md#memory-of-the-register-vm).

**A finding:** on aarch64 the loop has one jump that all instructions share, in spite of the `tail-dup` flags; on x86-64 it has 187. Seen with `scripts/hot-asm.py` on a cross build. The instruction counts are right for both, and the times in these documents are for x86-64.

**Against the judge's numbers** the published run agrees within 5 % for Otter but for the filtered table, which is the mend above, and four programs that allocate a lot, which are 10 to 13 % slower. The judge ran them in a small host of its own, we in the `otter` command, which has a second thread: with one idle thread more the small host is as slow (`b2_insert` 1.02 to 1.08 ms, `b3` 0.149 to 0.172, `e7` 1.33 to 1.46), and with the code of a8af812 the command is no faster. Where another language's number differs by more, the judge's has one digit (0.4 is 0.375 here), but for wasmi's text (-6 %, the program is written again) and Lua's nested record (-6 %) and Shards' arithmetic (+6 %), which were not looked into.
