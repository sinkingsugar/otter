# Resolution: register ownership and unchecked counters

- Record: 2026-12-28-efe1df7-opus-r2hx
- Author: Opus
- Created: 2026-12-28T11:51:11Z
- Review: [2026-12-28-9220729-astra-vpv5](../reviews/2026-12-28-9220729-astra-vpv5.md)
- Code: efe1df7588ea0c0946076c0cf849b08217bc3c09 (`integration`, clean working tree)
- Provenance: own work

## 2026-12-28-9220729-astra-vpv5#F1
- Disposition: fixed
- Change/reason: agreed, a proof gap. Checking the counter was measured first and costs too much: h4 shallow calls 1.548 to 1.934 ms with the llvm flags and 1.548 to 1.936 without, `math_short` 1.072 to 1.448 and 1.205 to 1.533. So the proof is closed. `Point::until` (`vm/code.rs`) is the latest instruction something arrives from, beside `from`; an arrival of the engine sets it to the greatest number. `Translator::counts` accepts a point in the loop only if both are inside it. `verify::counters` checks the register code independently of that: from each `LoopBackInt` it follows every way back, over the actual jumps, and fails at a place a run may start (`Bounds::starts`: the flow's start, and the entries after what the engine does), or at an instruction that names the counter or may write any slot, before a `LoopTest` or `LoopBack` of the same slot.
- Evidence: `vm::tests::a_loop_entered_past_its_test_looks_at_its_counter` has the review's IR, a loop the engine resumes in, and one that sets its counter: each gets `LoopBack`, an ordinary loop gets `LoopBackInt`, and the review's IR ends in "times is not an Int". `vm::tests::the_verifier_follows_every_way_to_a_trusted_counter` puts `LoopBackInt` into code with a jump from after the loop, and into code with another start: both are refused, the same loop without them is not. Planted faults, each caught: later sources, engine arrivals, or writes ignored by the translator; starts, jumps, or writes ignored by the verifier.

## The remark on `last_read`'s test
- Disposition: fixed
- Change/reason: right, the test set its value at pc 0, which is never taken. It is renamed for what it shows. `vm::tests::a_record_takes_the_value_of_a_slot_nothing_reads_again` asserts the flag on the emitted `SetSlot`: set for a value read from its own slot and through another name, not set for either when it is read again.
- Evidence: three planted faults, each caught by it: no value is ever taken, none through another name, or one that is read again.

## Checks at efe1df7 (Linux x86-64)
- `cargo test --workspace` (debug, where every translation is verified, the 600 default generated programs included): 621 passed. Clippy over the workspace and all targets, fmt: clean.
- Speed of the programs named above, before and after: no difference outside the noise of a busy machine.
- Not run yet, since the machine is needed quiet: Miri, the soak of generated programs, `bench/instructions`, wasm.
