# Limits of a run

Started 2026-12-29, branch `run-limits`. A host that runs a program it did not write can already limit its work (`Budget`: fuel, a deadline, cancellation). This adds a limit on its values, and mends what stood in the way: recursion on a mesh that did not compile the wire, compiling that grew without a bound in a few cases, and `Maybe`, which caught what no program may catch.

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
