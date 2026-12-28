# Benchmarks

Small programs, timed in Otter and in other languages. All rows are here, whichever way they came out. [bench/external](../bench/external/README.md) has the programs, the versions and the commands to measure them on your own machine.

## Conditions

- One x86-64 machine, one pinned core. The aarch64 build passes the tests, but **no aarch64 time has been measured**, and its loop is compiled in another way (see the end).
- Warm: each program does its work twice in one process, and the second time counts. Starting and compiling are not in it.
- No work limit. With one, half of the programs take 15 % longer or more; [a table is below](#with-a-work-limit).
- The other languages' programs are plain ports, not tuned by anyone who knows those languages well.
- "Otter" is built with the compiler flags of this repository, "no flags" without them, as a host gets it that does not copy them ([embedding.md](embedding.md#8-moving-to-the-register-vm-december-2026)).
- Otter is the `otter` command, which keeps a second thread for signals. In a host with one thread, programs that make many texts and tables are 5 to 13 % faster: glibc's allocator takes locks once a process has two. Found by giving a small host an idle thread, which made up all of the difference.
- All columns but the last are interpreters. LuaJIT appears twice: with its compiler off, and native. The native column shows what compiling at run time is worth.

A column on the right names the interpreters that are more than 3 % ahead of Otter, and by how much.

## All programs

Milliseconds, less is better.

<!-- all -->
Commit `c3f08e1`, 2026-12-28, Intel(R) Core(TM) i9-14900KF, Linux x86_64, one core; medians of 9 rounds, warm, in ms; load average 1.58 to 1.81, 1.75 in the middle. Raw samples: [`2026-12-28.json`](../bench/external/results/2026-12-28.json).

Lua 5.5: Lua 5.5.1; Luau: Luau 0.748, -O2, no native code; LuaJIT, `-joff`: LuaJIT 2.1.1794386141; Python: Python 3.14.10; wasmi: wasmi 2.0.6, programs by rustc -O; Shards 1.x: Shards 1.x at 37597927e, Release; Otter: rustc 1.98.1 (48a229cea 2026-09-01).

| Program | Otter | Otter, no flags | Lua 5.5 | Luau | LuaJIT, `-joff` | Python | Shards 1.x | wasmi | LuaJIT, native | Ahead of Otter |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|
| recursive Fibonacci of 30 | 9.45 | 9.36 | 25.9 | 29.8 | 21.6 | 43.1 |  | 11.5 | 2.49 |  |
| 10,000 keys added, looked up, walked | 1.52 | 1.55 | 2.24 | 1.92 | 0.944 | 1.82 | 6.46 |  | 0.716 | LuaJIT, `-joff` 1.6× |
| 10,000 keys added and looked up | 1.11 | 1.09 | 2.01 | 1.85 | 0.915 | 1.59 |  | 9.58 | 0.708 | LuaJIT, `-joff` 1.2× |
| text built, split, changed | 0.171 | 0.168 | 0.375 | 1.01 | 0.93 | 0.129 | 0.228 | 0.728 | 0.621 | Python 1.3× |
| the same, by `String.Join` | 0.172 | 0.172 |  |  |  |  |  |  |  |  |
| record fields set, with conversions | 0.273 | 0.284 | 1.49 | 0.91 | 0.9 | 1.18 | 0.806 |  | 0.568 |  |
| numbers to text and back | 0.194 | 0.204 | 1.27 | 0.77 | 0.821 | 0.838 | 0.66 |  | 0.578 |  |
| record fields set and read | 0.114 | 0.158 | 0.395 | 0.255 | 0.179 | 0.512 | 0.233 |  | 0.004 |  |
| a million rounds of arithmetic | 3.53 | 4.07 | 8.61 | 7.05 | 6.22 | 59.8 | 19.4 | 2.17 | 0.548 | wasmi 1.6× |
| a million small calls with a branch | 3.01 | 3.11 | 12.4 | 8.48 | 6.55 | 30.1 |  |  | 0.358 |  |
| mutual recursion | 3.37 | 3.2 | 10.4 | 14 | 10.3 | 14.1 |  |  | 0.765 |  |
| Takeuchi's function | 0.247 | 0.284 | 0.658 | 0.648 | 0.408 | 1.02 |  |  | 0.108 |  |
| recursion that builds text | 1 | 1.04 | 1.99 | 1.06 | 0.971 | 2.35 |  |  | 0.431 | LuaJIT, `-joff` 1.03× |
| a sequence summed by halves | 1.1 | 1.23 | 1.27 | 1.48 |  | 2.29 |  |  |  |  |
| mutual recursion, 200 deep | 13.5 | 12.8 | 41 | 40.9 | 40.3 | 55.1 |  |  | 2.77 |  |
| Fibonacci on floats | 1.03 | 1.27 | 2.35 | 2.7 | 1.87 | 4.87 |  |  | 0.239 |  |
| a sum 250 calls deep | 13.4 | 12.6 | 28.4 | 42.1 | 26.2 | 48.3 |  |  | 7.96 |  |
| a million one-step calls | 1.41 | 1.41 | 8.94 | 5.33 | 4.74 | 26.1 |  |  | 0.352 |  |
| a record of five fields | 0.155 | 0.178 | 0.289 | 0.223 | 0.15 | 1.17 |  |  | 0.007 | LuaJIT, `-joff` 1.04× |
| a function of four parameters | 0.401 | 0.467 | 1.97 | 0.845 | 1.41 | 6.95 |  |  | 0.104 |  |
| a call in the last place, 192 deep | 0.653 | 0.58 | 1.21 | 1.84 | 1.18 | 3.77 |  |  | 0.056 |  |
| a sequence passed down a recursion | 1.18 | 1.29 | 1.59 | 1.88 | 1.23 | 2.51 |  |  | 0.125 |  |
| a record in a record, made anew | 1.76 | 1.79 | 3.12 | 1.37 | 2.05 | 3.33 |  |  | 1.5 | Luau 1.3× |
| 64 keys, made as text and looked up | 3.36 | 3.44 | 4.19 | 3.09 | 2.18 | 7.82 |  |  | 1.41 | LuaJIT, `-joff` 1.5×, Luau 1.09× |
| a line written, split, read | 2.79 | 2.8 | 9 | 8.22 | 7.1 | 3.73 |  |  | 6.36 |  |
| Map, Filter, Reduce over 12 numbers | 1.48 | 1.55 | 3.37 | 2.17 | 2.11 | 1.71 |  |  | 1.32 |  |
| a balance charged or filled up | 0.504 | 0.652 | 2.82 | 1.44 | 1.87 | 3.57 |  |  | 1.16 |  |
| words counted | 3.55 | 3.66 | 2.98 | 1.92 | 1.67 | 3.57 |  |  | 0.9 | LuaJIT, `-joff` 2.1×, Luau 1.8×, Lua 5.5 1.2× |
| a table made, filtered, looked up | 3.04 | 3.16 | 4.19 | 3.21 | 1.9 | 4.58 |  |  | 1.41 | LuaJIT, `-joff` 1.6× |
| a list of records walked | 2.58 | 2.64 | 1.25 | 0.94 | 0.578 | 1.77 |  |  | 0.185 | LuaJIT, `-joff` 4.5×, Luau 2.7×, Lua 5.5 2.1×, Python 1.5× |
| a record copied, then changed | 5.59 | 5.69 | 5.16 | 2.99 | 2.68 | 6.24 |  |  | 0.135 | LuaJIT, `-joff` 2.1×, Luau 1.9×, Lua 5.5 1.08× |

| Beside | Otter ahead | behind | within 3 % | programs |
|---|---:|---:|---:|---:|
| Lua 5.5 | 27 | 3 | 0 | 30 |
| Luau | 25 | 5 | 0 | 30 |
| LuaJIT, `-joff` | 20 | 9 | 0 | 29 |
| Python | 27 | 2 | 1 | 30 |
| Shards 1.x | 6 | 0 | 0 | 6 |
| wasmi | 3 | 1 | 0 | 4 |
| LuaJIT, native | 5 | 24 | 0 | 29 |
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

A host can bound a run's work, time and cancellation. Then the VM counts, a straight line of instructions at a time, and some instructions that are done together without a limit are done one by one. It is a small host here, with one thread, so its first column is not quite the table's above.

<!-- limit -->
Of 31 programs, a limit that is not reached costs 15 % in the middle, and under 10 % on 14. From the same session and file as the tables after this one.

| Program | without | with | |
|---|---:|---:|---:|
| `c4_text_tree` | 0.999 | 1.76 | +76 % |
| `e7_map_filter_reduce` | 1.31 | 2.07 | +58 % |
| `b4_structured_read_write` | 0.273 | 0.394 | +44 % |
| `f2_filter_table` | 2.94 | 3.95 | +35 % |
| `f1_word_count` | 3.58 | 4.75 | +33 % |
| `b5_pure_conversions` | 0.198 | 0.257 | +30 % |
| `b3_string_ops_join` | 0.158 | 0.201 | +27 % |
| `d1_mutual` | 13.5 | 17.1 | +27 % |
| `b3_string_ops` | 0.154 | 0.195 | +27 % |
| `c2_mutual` | 3.39 | 4.29 | +26 % |
| `b6_pure_dict_access` | 0.109 | 0.136 | +25 % |
| `d2_float_fibonacci` | 1.02 | 1.26 | +23 % |
| `c3_tak` | 0.246 | 0.295 | +20 % |
| `b2_dict_ops` | 1.46 | 1.73 | +19 % |
| `e6_split_numbers` | 2.78 | 3.29 | +18 % |
| `c5_split_sum` | 1.14 | 1.31 | +15 % |
| `d5_record_five` | 0.158 | 0.178 | +13 % |
| `b2_insert` | 1.02 | 1.12 | +9 % |
| `b7_pure_math` | 3.58 | 3.79 | +6 % |
| `e3_sequence_fold` | 1.16 | 1.22 | +5 % |
| `b1_fibonacci` | 9.47 | 9.93 | +5 % |
| `e8_accounts` | 0.504 | 0.525 | +4 % |
| `c1_calls` | 3.01 | 3.09 | +3 % |
| `e1_four_parameters` | 0.401 | 0.41 | +2 % |
| `e2_tail_walk` | 0.648 | 0.66 | +2 % |
| `d3_deep_sum` | 13.5 | 13.7 | +1 % |
| `f3_record_list` | 2.61 | 2.64 | +1 % |
| `d4_shallow_calls` | 1.41 | 1.43 | +1 % |
| `e5_table_64_keys` | 3.37 | 3.4 | +1 % |
| `e4_nested_record` | 1.76 | 1.76 | +0 % |
| `f4_record_snapshot` | 5.52 | 5.51 | -0 % |
<!-- end limit -->

## Beside Shards 1.x: many instances, long chains

Otter was begun because Shards 1.x composes a wire again for each instance. What these show is where that pays and where it does not: Shards 1.x is ahead with a hundred instances, on middling chains of floats and vectors, and in pushing onto a sequence something else holds. The function that is called is so small that Otter puts it into its caller when composing, so that row shows no calls.

<!-- shards -->
Commit `c3f08e1`, 2026-12-28, Shards 1.x at 37597927e, Release, the same machine and core; medians of 5 rounds; load average 1.23 to 1.58. Raw numbers: [`2026-12-28-shards.json`](../bench/external/results/2026-12-28-shards.json).

| ns for each instance and tick | Otter | Shards 1.x | Ahead |
|---|---:|---:|---|
| 100 instances with a little work each | 103 | 68.4 | **Shards 1.x 1.5×** |
| 1,000 instances with a little work each | 102 | 155 | Otter 1.5× |
| 10,000 instances with a little work each | 104 | 546 | Otter 5.3× |
| a wait inside 1 nested call taken up again | 46 | 112 | Otter 2.4× |
| a wait inside 4 nested calls taken up again | 46.1 | 119 | Otter 2.6× |
| a wait inside 16 nested calls taken up again | 46.1 | 139 | Otter 3.0× |
| a wait inside 32 nested calls taken up again | 46.1 | 144 | Otter 3.1× |

| ns for a chain, by its length | Otter | Shards 1.x | Ahead |
|---|---:|---:|---|
| add an Int, 8 times | 3.75 | 14.4 | Otter 3.8× |
| add an Int, 64 times | 28.6 | 62.6 | Otter 2.2× |
| add an Int, 256 times | 95.3 | 291 | Otter 3.0× |
| add a Float, 8 times | 7.01 | 13.9 | Otter 2.0× |
| add a Float, 64 times | 81.5 | 70.5 | **Shards 1.x 1.2×** |
| add a Float, 256 times | 341 | 349 | within 3 % |
| add a vector of four, 8 times | 7.37 | 14.4 | Otter 2.0× |
| add a vector of four, 64 times | 84 | 70.7 | **Shards 1.x 1.2×** |
| add a vector of four, 256 times | 342 | 351 | within 3 % |
| take an element, 8 times | 9.98 | 47.2 | Otter 4.7× |
| take an element, 64 times | 82.6 | 353 | Otter 4.3× |
| take an element, 256 times | 324 | 1,489 | Otter 4.6× |
| take a field, 8 times | 9.06 | 30.4 | Otter 3.4× |
| take a field, 64 times | 76.5 | 183 | Otter 2.4× |
| take a field, 256 times | 294 | 861 | Otter 2.9× |
| call a function, 8 times | 3.9 | 153 | Otter 39.2× |
| call a function, 64 times | 28.7 | 1,116 | Otter 38.8× |
| call a function, 256 times | 94.9 | 4,632 | Otter 48.8× |
| push onto a sequence something else holds, 8 times | 109 | 158 | Otter 1.4× |
| push onto a sequence something else holds, 64 times | 381 | 269 | **Shards 1.x 1.4×** |
| push onto a sequence something else holds, 256 times | 1,389 | 741 | **Shards 1.x 1.9×** |
<!-- end shards -->

## What these numbers do not say

- They are small programs. None is an application, and none waits for a network or a disk.
- Memory, start-up and the time to compile are not in the tables. A script of a few hundred lines compiles in milliseconds; there is no comparison with others.
- Times move by a few percent with where the compiler puts the code. Differences under 3 % are not called either way.
- On x86-64 each of the VM's instructions ends in a jump of its own, 187 of them in the loop. On aarch64 the compiler makes one shared jump in spite of the flags (looked at in a cross build; instruction counts are gated there, times are not). Expect other ratios on such a machine, and measure.
