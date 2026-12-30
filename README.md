# Otter

Otter is a small language for the part of a program that changes often: game and app logic, automations, tools an agent writes and a host runs. A script is a pipeline of building blocks (*shards*). It is compiled and type-checked before anything runs, and it runs inside a Rust program or from the command line.

```otter
// The fields of `line` are checked when the script is compiled, not when a
// customer's order comes in: `line.unit` would not compile.
@fn(Price input: {item: String units: Int} output: Int params: {} {
  = line
  line.item
  | Match(["pen" {120} "book" {1450}] default: {0})
  | Math.Multiply(line.units)
})

// A wire is a program of its own. While one waits, the others go on.
@wire(quote {
  Pause(0.2)
  Price
})

{item: "pen" units: 3} | Spawn(quote) = pens
{item: "book" units: 2} | Spawn(quote) = books

Wait(pens) | ExpectInt = a
Wait(books) | ExpectInt = b
["Total: " (a | Math.Add(b))] | String.Format | Log
```

This is [`examples/quotes.otr`](examples/quotes.otr). It prints `Total: 3260` after 0.2 seconds, not 0.4: both quotes wait at once.

## Try it

You need [Rust](https://rustup.rs); the right toolchain is fetched on the first build. There are no binary releases yet.

```sh
git clone https://github.com/sinkingsugar/otter && cd otter
cargo install --path crates/otter-cli   # the `otter` command

otter run examples/quotes.otr
otter check examples/quotes.otr         # compile only; --json for tools
otter watch examples/quotes.otr         # run, and take edits while it runs
otter search text                       # find a shard
otter describe String.Split             # and what it takes, as JSON
```

A mistake is found before the script starts, and says where:

```text
quotes.otr:7:24: compose error: {item: String units: Int} has no key `unit` (keys: item, units) [unknown-key]
  7 |   | Math.Multiply(line.unit)
    |                        ^
  did you mean: units
```

## Put it in a program

The crates are not on crates.io; depend on them by git or path.

```toml
[dependencies]
otter-core = { git = "https://github.com/sinkingsugar/otter" }
otter-lang = { git = "https://github.com/sinkingsugar/otter" }
```

```rust
  // What a script may use is what the host puts in the catalog.
  let catalog = Catalog::new(&[shards::CATALOG]).expect("no shard is there twice");
  let script = Source::new("greet.otr", r#"["Hello, " @name] | String.Join | Log"#);
  let given = [("name".into(), "Ada".into())].into();
  match Program::load(script, &catalog, &given) {
    Ok(program) => {
      let report = program.run().expect("starts");
      assert!(report.succeeded());
    }
```

The whole file is [`crates/otter-lang/examples/embed.rs`](crates/otter-lang/examples/embed.rs). [Embedding Otter](docs/embedding.md) shows how to add shards of your own, keep a session warm while its script is edited, offer scripts as tools to an agent, and limit what a run may spend. Copy the compiler flags of [`.cargo/config.toml`](.cargo/config.toml) into your workspace: Cargo does not pass them on, and the times below are with them ([what they give](docs/embedding.md#8-moving-to-the-register-vm-december-2026)).

## What is particular about it

- **Compiled as a whole, once.** Types, record fields, unknown names and missing cases are errors before the first shard runs. One compiled wire is shared by all its instances; an instance is only its own state.
- **Waiting is part of the language.** `Pause`, `Wait`, an HTTP request: a wire that waits gives way to the others, on one thread, without callbacks or `async`. The host drives it tick by tick, or lets it run.
- **No code is generated at run time.** Scripts become compact instructions for an interpreter, so Otter can run where making executable memory is not allowed. CI runs its tests on Linux and macOS, on WebAssembly (WASI), and on three ESP32 chips in an emulator.
- **Records are values.** Changing a record never changes it under another name. It is changed in place when nothing else holds it.
- **Edits keep state.** A running session takes a new version of a function at its next call; loops, counters and waits elsewhere stay.
- **Hosts can bound a run**: work, call depth, time, cancellation, and which files it may see.

## How fast

Milliseconds, warm, on one x86-64 core; less is better. These are interpreters, LuaJIT with its compiler off (`-joff`).

<!-- short -->
| Program | Otter | Lua 5.5 | Luau | LuaJIT, `-joff` | Python | wasmi | Ahead of Otter |
|---|---:|---:|---:|---:|---:|---:|---|
| recursive Fibonacci of 30 | 9.45 | 25.9 | 29.8 | 21.6 | 43.1 | 11.5 |  |
| 10,000 keys added and looked up | 1.11 | 2.01 | 1.85 | 0.915 | 1.59 | 9.58 | LuaJIT, `-joff` 1.2× |
| text built, split, changed | 0.171 | 0.375 | 1.01 | 0.93 | 0.129 | 0.728 | Python 1.3× |
| record fields set, with conversions | 0.273 | 1.49 | 0.91 | 0.9 | 1.18 |  |  |
| a million rounds of arithmetic | 3.53 | 8.61 | 7.05 | 6.22 | 59.8 | 2.17 | wasmi 1.6× |
| a record in a record, made anew | 1.76 | 3.12 | 1.37 | 2.05 | 3.33 |  | Luau 1.3× |
| a balance charged or filled up | 0.504 | 2.82 | 1.44 | 1.87 | 3.57 |  |  |
| words counted | 3.55 | 2.98 | 1.92 | 1.67 | 3.57 |  | LuaJIT, `-joff` 2.1×, Luau 1.8×, Lua 5.5 1.2× |
| a list of records walked | 2.58 | 1.25 | 0.94 | 0.578 | 1.77 |  | LuaJIT, `-joff` 4.5×, Luau 2.7×, Lua 5.5 2.1×, Python 1.5× |
<!-- end short -->

[All programs, the conditions and the losses](docs/benchmarks.md) are on their own page, native LuaJIT among them. [The programs and the runner](bench/external/README.md) are in the repository, so you can measure them on your machine. These are small programs and say little about an application.

## Not there yet

- **Strangers' source.** A run can be bounded, its work and [its values](docs/run-limits.md); compiling cannot yet. A source of a few kilobytes can be written that takes seconds and gigabytes to compile. Do not compile source from people you do not trust.
- **A wait does not survive the process.** It cannot be saved and taken up later.
- No releases, no stable interface yet, no debugger or editor plug-in.

[What comes next](docs/current-state.md#what-comes-next) lists the open points with their reasons.

## Documents

| | |
|---|---|
| [Architecture](docs/architecture.md) | from source to running code, and how it is checked |
| [Embedding](docs/embedding.md) | hosts, their shards, sessions, tools, limits |
| [Benchmarks](docs/benchmarks.md) | all rows, conditions, limits |
| [Functions and scope](docs/golden-path.md) | the contract of the language's core |
| [Compile-time code](docs/metaprogramming.md) | `#( )`, `@if`, flow parameters |
| [Values and types](docs/values-and-types.md) | what a value is, what a type admits |
| [ESP32](docs/esp32.md) | the firmware example |
| [Current state](docs/current-state.md) | what is done, decided, and open |

Working on Otter itself, with or without an agent, starts at [AGENTS.md](AGENTS.md).

## The crates

| Crate | |
|---|---|
| `otter-core` | the runtime: composing, the VM, the scheduler, the core shards |
| `otter-lang` | the language: parser, `check`, `run`, sessions, tools |
| `otter-cli` | the `otter` command |
| `otter-io` | HTTP and files, on Tokio; native only |
| `otter-text` | regular expressions, hashes, UUIDs, numbers as bytes |
| `otter-crypto` | HMAC, P-256 key agreement, AES-GCM, secure random bytes |
| `otter-sqlite` | read-only SQLite queries; native only |
| `otter-shell` | processes and terminal sessions, sandboxed on request; native only |

Otter succeeds [Shards](https://github.com/fragcolor-xyz/shards) 1.x. `.shs` files are still read, and 1.x's designs are in `docs/` where they explain a choice.

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

## License

[Apache-2.0](LICENSE-APACHE) or [MIT](LICENSE-MIT), at your option. Contributions are taken under both, without further terms.
