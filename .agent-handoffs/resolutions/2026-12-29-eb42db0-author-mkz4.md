# Resolution: PR 22 run limits
- Record: 2026-12-29-eb42db0-author-mkz4
- Author: the author of the change, mkz4
- Created: 2026-12-29T17:18:56Z
- Review: [2026-12-29-a4c38b0-astra-swb6](../reviews/2026-12-29-a4c38b0-astra-swb6.md)
- Code: eb42db00ffc8e0dad29af07f974983252123be05
- Provenance: own work. Each test was seen to fail before the change, but for F2's, which was seen to fail with the charge taken out.

## 2026-12-29-a4c38b0-astra-swb6#F1
- Disposition: fixed
- Change/reason: one writer measures and writes JSON (`json::length`, `json::write`), so the size is exact. A tool's output is measured in the form it is returned in, raw, as JSON or as text, before any of it is made. `ToJson` and a definition's parameters use the same.
- Evidence: `what_a_call_returns_is_within_its_value_limit` (exact and one byte less, for each form, and the reported case), `lengths_are_those_of_what_is_written`.

## 2026-12-29-a4c38b0-astra-swb6#F2
- Disposition: fixed
- Change/reason: `ToLEB128` charges the encoded length first, signed and unsigned. `ToHex` of an Int had the same fault.
- Evidence: `every_counted_shard_counts` goes over the core's catalog mechanically; it found the second.

## Static follow-up
- Disposition: fixed
- Change/reason: confirmed: a wide callee was built, 656 KB of it, with fuel for 1,000 bytes. Frames are now paid for before they are built, for calls, blocks and what a reload moves.
- Evidence: `a_frame_is_paid_for_before_it_is_built`.
