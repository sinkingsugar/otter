# AGENTS.md

Shared working instructions for coding agents in this repository.

## What this is

Otter: a language and its new Rust runtime, the successor to Shards 1.x. The project was renamed from shards2 on 2026-10-11, and the language from Shards to Otter on 2026-10-17: in messages, docs and comments the language is Otter. "Shard" still names a building block (a shard, the catalog's shards, `otter_core::shards`), and "Shards 1.x" or "1.x" names the old system. Script files: `.otr` is preferred for new files; `.otter` and the 1.x-era `.shs` are accepted too, and existing `.shs` files need not be renamed. Nothing picks, filters or defaults an extension (the CLI, `@include`/`@read` and the watcher use a name as written), and tests cover all three (`otter-cli/tests/cli.rs`, `includes_name_any_extension` in `otter-lang/tests/lang.rs`); keep it that way. The 1.x implementation (C++ core with Rust modules) lives at `fragcolor-xyz/shards`, usually checked out at `../shards`. Use it to learn what a feature is for, and for tests and reusable Rust code, but do not copy its runtime architecture. Its author's view: the intent was good, the execution often was not. Do not treat 1.x behavior as correct by default: when "1.x does X", decide whether X is good, choose the better design, and list the difference under "Deviations from 1.x" in `docs/current-state.md`.

Status: the core prototype is done and validates the design. The runtime has **one scheduler**: the iterative, directly resumable engine in `stackless/` (golden path M4). The stackful prototype scheduler was deleted after the M4 gate passed; nothing is written for two backends any more.

## Start a session here

1. Read [README.md](README.md) and [docs/current-state.md](docs/current-state.md).
2. Inspect `git status --short` and `git log -5 --oneline`. Preserve existing work; the status document is a dated checkpoint, not a substitute for inspecting the checkout.
3. Read the design documents relevant to the task below. Current decisions take precedence over historical proposals and benchmark plans.
4. Check [.agent-handoffs/](.agent-handoffs/README.md) for reviews and responses relevant to the task. Use the [review-handoff skill](skills/review-handoff/SKILL.md) to publish findings, address reviews or verify fixes. Discovery alone does not authorize unrelated fixes; implementation claims remain unverified until a verification record supplies evidence.

This repository should be usable without previous chat history or private agent memory. Keep durable decisions and unfinished work in the repository.

## Read first

- `docs/architecture.md`: how it works now, from source to register code, and how it is checked. Start here.
- `docs/golden-path.md`: the approved plan for the current work (functions, scope, the stackless engine, values). It is the contract for milestones M0 to M7 and overrides older statements in the documents below where they conflict.
- `docs/metaprogramming.md`: the contract for M8 to M10 (compose-time evaluation, flow parameters, code as data and hygienic macros).
- `docs/host-requirements.md`: what a production host needs that 2.0 lacks (objects, services, cleanup on exit, concurrency, host exchange, runtime compilation, the C API, catalog and modules), with proposed decisions awaiting the maintainer.
- `docs/performance-gates.md`: the plan for strict runtime gates (Valgrind instruction and allocation counts per iteration, a wall-clock A/B tool), which land before Track A1.
- `docs/shards-2-compose-split.md`: the design and the source of truth for the core model. Read it before changing core code.
- `docs/prototype-shard-contract.md`: the shard contract (the decisions that replace 1.x's `shards.h`).
- `docs/benchmarks.md`: current times beside other languages, losses included; `bench/external/README.md` has the runner. `docs/runtime-recovery.md`: the register VM's bars, results and misses.
- `docs/stackless-experiment.md`: the scheduler experiment and decision (historical: stackful is gone), the shared shard APIs, and the matched benchmarks against 1.x.
- `docs/shard-metadata-and-compose.md`: metadata, argument decoding, structured diagnostics, and the completed catalog work.
- `docs/values-and-types.md`: tables, float vectors, type sets and the acceptance rule.
- `docs/embedding.md`: how a host crate adds its own shards and runs scripts (the guide for downstream projects).
- `docs/ai-first-roadmap.md`: a reference copy of the strategy. The canonical version is in the 1.x repo.

## Layout

- `crates/otter-core`: compose (`compose.rs`, to the instructions of `inline.rs`), the VM (`vm/`: those as register code, the loop that runs it, the flat stack of calls), the shard contract (`shard.rs`), the scheduler (`stackless/`: frame arena, engine, mesh), shared lifecycle helpers (`lifecycle.rs`), and the prototype shards (`shards/`).
- `crates/otter-io`: I/O shards (`Http.Get`) on a shared Tokio runtime, following 1.x's HTTP module. Native only.
- `crates/otter-text`: text shards that need third-party crates: `Regex.*` on the Rust `regex` engine, `Hash.*` (SHA-2, SHA-1, MD5, BLAKE2b, BLAKE3, XXH3), `UUID` and `NanoID`; and `NumberToBytes`/`BytesToNumber`, which need no crate but would cost the core's list. Native and wasm; not in the ESP32 firmware.
- `crates/otter-crypto`: `Hmac.Sha2-256`, `P256.PublicKey`, `P256.SharedSecret`, `AesGcm.Encrypt`/`Decrypt`, `ConstantTime.Is`, `RandomBytes`, each a thin wrapper of a RustCrypto crate. No algorithm is written by hand, no secret goes into a message, and keys are taken as variables, never as literals. Native (iOS included) and wasm; not in the ESP32 firmware.
- `crates/otter-sqlite`: `Db.Query`, read-only SQLite queries on rusqlite 0.41 with the bundled SQLite (a change of line is a breaking change for hosts that link it too). Native only (desktop and iOS); keeps C out of `otter-io`.
- `crates/otter-shell`: one-shot process execution (`Process.Run`, `Process.Shell`, `Process.Env`, `Process.Cwd`, `Process.Which`) on `tokio::process` and persistent interactive PTY shell sessions (`Shell.Open`, `Shell.Exec`, `Shell.Send`, `Shell.WaitFor`, `Shell.Read`, `Shell.Write`, `Shell.Resize`, `Shell.IsAlive`, `Shell.Close`, object `Shell.Session`) on `portable-pty` behind the default-on `pty` feature. Native only (tested on Unix; Windows code paths compile for `cmd.exe`/PowerShell/ConPTY but are not yet covered by CI); kept separate from `otter-io` so hosts do not grant command execution implicitly.
- `crates/otter-lang`: the language frontend: hand-written lexer and parser with spans, lowering to `WireDef`/`ShardDef` with a source map, and `check`/`run` (`docs/surface-syntax-review.md`).
- `crates/otter-cli`: the `otter` command (`check [--json]`, `run`, `watch`, `describe`, `search`, `catalog`, `tool`).
- `bench/`: benchmarks matched with 1.x (`shards-1x/`, `http-concurrency/`), compose costs gated in CI (`compose/`), and the authoring eval (`authoring/`, golden path §8; its README says how to run it).
- `examples/tools`: tool scripts a host loads at run time (`otter_lang::Tool`, `docs/embedding.md` §6), with their tests in `otter-cli/tests/cli.rs`.
- `examples/lib`: libraries in Otter to `@include` or copy (`protobuf.otr`, the wire format), tested in `otter-crypto/tests/crypto.rs`.
- `examples/esp32`: ESP-IDF firmware embedding the core and frontend on the stackless scheduler; a separate workspace with its own lockfile (`docs/esp32.md`).

## Core rules

- **Compose once, instantiate many.** Shard compose output (`Compiled`) is shared and immutable. Per-instance runtime state (`State`) is separate and small. Never put compose output in per-instance state, and never mutate shared compiled data to change one instance's behavior.
- **Compose is deterministic.** It depends only on inputs declared through `ComposeCtx`. No hidden reads of the filesystem, clock or host state.
- **Device- and connection-bound resources** (GPU objects, sockets, DB connections) are not stored in `Compiled`. They are resolved through services scoped to their owning context.
- **Rust hosts, C++ is consumed.** C/C++ libraries go behind binding crates. Unsafe code needs a documented lifetime contract.

## Writing shards

Choose the shard API by what the shard does:

- **Cannot suspend** (most shards): implement `LeafShard` (`shards/leaf.rs`). "Leaf" means it never suspends, not that it does little work.
- **Waits on async I/O**: implement `AsyncShard` (`shards/async_shard.rs`) once. `start` returns one future per operation, from owned inputs. Spawn I/O through `otter-io`'s shared runtime (`otter_io::runtime::spawn`); never put a runtime or reactor inside a shard, and never block. Race every await of in-flight work against the cancellation token: dropping a Tokio `JoinHandle` alone only detaches the task.
- **Runs nested flows, outside the core** (a retry, a timeout, a container): implement `ControlShard` (`shard.rs`, `docs/embedding.md`): `resume` says which flow to enter with what input, or what to output; the engine runs the flows. `Maybe` is written this way.
- **Suspends or runs nested flows, in the core** (control flow like `When`, `Repeat`, `Match`): implements the full `Shard` contract (`shard.rs`). Its description, compose logic and compiled type live in `shards/mod.rs` or `shards/control.rs`; a composite exposes a `Control` description and the engine (`stackless/engine.rs`) enters its children and owns and resets its continuation (adapters in `stackless/shards.rs`). A directly suspending leaf (like `Pause`) keeps its resume point in `State` and resets it on every exit other than `Suspend`, including errors. Keep this set small and explicit.
- **Lifecycle**: use `lifecycle.rs` (`cleanup_each`, `instantiate_all`) for anything that instantiates or cleans up child flows, so every cleanup is attempted even when one panics.
- **Describing a shard** (`docs/shard-metadata-and-compose.md`): give it a `ShardDesc` with its parameter declarations as a `static`, and read arguments in compose through the decoded `Args` accessors, not by position. Write all prose (summary, help, parameter help) through `shard_doc!`, so the `docs` feature can compile it out for small builds. Never duplicate a name, version or parameter list: attach the implementation to the one description (`ShardType::new(desc).implemented_by::<S>()`), and add the shard to its crate's `CATALOG` list. Report compose errors as structured `Error::Diagnostic`s.
- **Tests**: acceptance tests live in `tests/prototype.rs`, `tests/trampoline.rs`, `otter-io/tests/http.rs`, `otter-text/tests/text.rs`, `otter-crypto/tests/crypto.rs`, `otter-sqlite/tests/sqlite.rs` (native only) and `otter-lang/tests/lang.rs`; the ESP32 firmware reruns the core and frontend suites in QEMU, so new behavior gets a test there, with device-sized fixtures where a case would exceed the device's memory.

## Scope

The prototype milestone is complete. Next is porting the language front end and the first real modules. Port incrementally, keep the suite passing natively, on WASI and on ESP-IDF, and propose larger scope increases (graphics, physics, browser wasm) to the user instead of starting them. The gfx/physics 1.x baseline (design doc §5) comes before graphics porting.

## Commands

- `cargo check --workspace`
- `cargo test --workspace`
- `cargo fmt --all` and `cargo fmt --manifest-path examples/esp32/Cargo.toml --all` before committing (2-space indent, see `rustfmt.toml`)
- `cargo clippy --workspace --all-targets -- -D warnings`
- performance: a fast path does not get slower. The instruction gate (`bench/instructions`) and hot-asm fail on any change; a baseline refresh that accepts a regression anywhere needs the maintainer's explicit approval, asked before committing it, with the measured numbers (refreshes for new workloads and improvements need none). Complex value kinds never touch the plain-value paths: `vm::execute` does an instruction in place only on plain values, everything else goes through a small helper or `vm::slow`, and a helper takes slots as raw pointers, since what it reads may go with what it overwrites (lesson 10 in `docs/runtime-performance-overview.md`). Without a limit the loop carries nothing of the metering (`METERED`). Judge every change on both architectures: CI's `instructions` jobs compare a pull request with its base on x86-64 and aarch64, and locally `python3 bench/instructions/run.py --qemu aarch64` counts aarch64 under QEMU (`bench/instructions/README.md`)
- docs off: `cargo test -p otter-core -p otter-io -p otter-text --no-default-features --test metadata --test catalog` and `cargo test -p otter-lang -p otter-crypto --no-default-features`
- release nesting: `cargo test --release -p otter-lang --test lang nesting_up_to_the_limit`
- TLS: `cargo clippy -p otter-io --all-targets --features rustls-ring -- -D warnings`
- wasm lint: `cargo clippy -p otter-core -p otter-lang -p otter-text -p otter-crypto --target wasm32-wasip1 --lib --tests -- -D warnings`
- hot code: `python3 scripts/hot-asm.py --check bench/hot-asm/aarch64-apple-darwin.txt` (on Apple Silicon) summarizes the disassembly of the VM loop and the engine step; run it with `--compare REV` before and after any change to `vm/` or `stackless/engine.rs`, and refresh the baseline when the change is intended, saying why in the commit (`docs/runtime-performance-overview.md`, lessons 6 and 7). CI's `hot-asm` job (macOS) fails on any difference and uploads the summary it measured (`gh run download RUN -n hot-asm-aarch64-apple-darwin`), so a refresh needs no Mac. Native builds use `.cargo/config.toml`'s block alignment, and the gates (hot-asm, instructions) build with one codegen unit in their own target directories; compare builds only with the same flags
- compose costs: `cargo run --release -p otter-lang --example bench_compose -- --check bench/compose/baseline.txt` (CI's `bench` job; after an intended allocation change, regenerate with `--write` and say why in the commit, see `bench/compose/README.md`)
- instructions per iteration: CI's `instructions` jobs (x86-64 and aarch64 Linux, Cachegrind) check `bench/instructions/TARGET.txt` exactly; nothing to run locally. After an intended change, commit the baselines the jobs upload and say why (`bench/instructions/README.md`). On Linux, `python3 bench/instructions/run.py --check`; on any OS, `--allocations-only`
- wall-clock A/B: the `perf-ab` workflow (macOS) compares every pull request with its base and writes the table to the job summary (`scripts/perf-ab.py BASE`, docs/performance-gates.md §3.1); report-only until its noise floor is measured
- wasm tests: `cargo test -p otter-core --test prototype --test metadata --target wasm32-wasip1 --no-run`, `cargo test -p otter-lang --test lang --target wasm32-wasip1 --no-run`, `cargo test -p otter-text --test text --test catalog --target wasm32-wasip1 --no-run` and `cargo test -p otter-crypto --test crypto --target wasm32-wasip1 --no-run`, then run each emitted test `.wasm` with `node scripts/run-wasi.mjs <path>`. Install the target with `rustup target add wasm32-wasip1` if needed. Benchmark examples are native-only; do not use `--all-targets` for wasm.

The toolchain is pinned in `rust-toolchain.toml`. CI runs fmt, clippy and tests on Linux and macOS, clippy for the `rustls-ring` build, the suite on wasm (Node WASI), the compose cost check, the instruction gate (Linux x86-64 and aarch64, Cachegrind), and a wall-clock A/B on pull requests (macOS). A separate workflow links the ESP32 firmware for three chips and boots each in Espressif's QEMU (`scripts/esp32-qemu.sh`) when the core, frontend or example change; it needs no local run, but when `otter-core` or `otter-lang` gain or change a dependency, refresh `examples/esp32/Cargo.lock` (`cargo update -w` in `examples/esp32`), since the firmware builds with `--locked`.


## Git

Golden-path work (`docs/golden-path.md`) happens on the `golden-path` branch, with a draft pull request to `main` so CI runs on every push; other work goes on `main`. Commit after the full check set above passes locally, push, and watch the CI run (`gh run watch`); CI runs on pushes to `main` and on pull requests. Review findings from Astra are addressed in follow-up commits with regression tests.

## Private projects

Do not name or describe private downstream projects anywhere in this repository: docs, code, tests, records or commit messages. Refer to them generically ("an external host"). This repository is meant to be public.

## Keep the handoff current

When a milestone or decision changes, update `docs/current-state.md` and the relevant design document. Keep this file for stable working rules, and the README for orientation. Record what is implemented, what remains, and what was actually verified; distinguish reported CI results from local checks. Avoid copying test counts or benchmark tables into multiple handoff files. `.github/workflows/ci.yml` is the executable reference for CI commands.

A new session should not need temporary files from a previous review. Regression tests belong in the repository; `/tmp` reproductions are supplementary evidence only. Keep `CLAUDE.md` as an entry point to these shared instructions rather than a second copy.
