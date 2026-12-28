# Otter beside other languages

The same small programs in Otter (`otr/`), Lua (`lua/`, which also runs in Luau and LuaJIT), Python (`py/`), WebAssembly (`wasm/programs.rs`) and Shards 1.x (`shs/`), and one runner for all. The published numbers are in [docs/benchmarks.md](../../docs/benchmarks.md); this page is for measuring them yourself.

## Run it

```sh
cargo build --release -p otter-cli          # from the root of the repository
bench/external/references.sh                # Luau and wasmi, into references/ here
python3 bench/external/run.py               # a table of what was found
python3 bench/external/run.py --only '^f'   # some programs
```

The runner leaves out what it does not find. For numbers to keep, use a quiet machine, one fast core and more care:

```sh
CARGO_TARGET_DIR=target/plain RUSTFLAGS="--cap-lints=warn" cargo build --release -p otter-cli
python3 bench/external/run.py --cpu 4 --max-load 3 --rounds 9 \
  --otter otter=target/release/otter --otter plain=target/plain/release/otter \
  --out bench/external/results/DATE.json
python3 bench/external/run.py --publish bench/external/results/DATE.json
```

`--publish` writes the tables of the documents from one file of samples, and refuses one with a failed program or measured on changed sources. Nothing in them is typed in by hand. The second build is Otter without the flags of `.cargo/config.toml`: a `RUSTFLAGS` of your own replaces them.

## What is measured

- Every program does its work twice in one process and times itself. A sample is the second time, so starting, compiling and the first run are not in it.
- A round runs every program once in every language, in an order drawn anew. The tables show medians over the rounds. The files in `results/` hold each sample.
- The results are compared across languages. A difference or an error fails the run. `b4` to `b6` check inside the program instead.
- No work limit is set. `shards.py` measures what one costs.
- The ports are plain. They do what the Otter program does, in the way the language's manual teaches, and nobody who knows these languages well has tuned them. Corrections are welcome.

`shards.py` does the same for what has no row there: many instances, deep waits and long chains beside Shards 1.x, and the cost of a work limit. Its first lines say how.

## The references

| Column | Version of the published run | From | Settings |
|---|---|---|---|
| Lua 5.5 | 5.5.1 | [lua.org](https://www.lua.org/ftp/) or a package | none |
| Luau | 0.748 | `references.sh`: the crate `luau0-src` 0.24.1+luau748, by its checksum | interpreter; optimization 2, debug 1; `luau/main.cpp` |
| LuaJIT, `-joff` | 2.1.1794386141 | [luajit.org](https://luajit.org/) (rolling) or a package | interpreter only |
| LuaJIT, native | the same | | compiles to machine code |
| Python | 3.14.10 | [python.org](https://www.python.org/) or a package | none |
| wasmi | 2.0.6 | `references.sh`: `wasm/Cargo.lock` | interpreter; programs by the repository's `rustc -O` |
| Shards 1.x | commit `37597927e`, Release | [fragcolor-xyz/shards](https://github.com/fragcolor-xyz/shards), its own build | `--shards PATH` |

`--lua`, `--luajit`, `--luau` and `--python` name other binaries.

WebAssembly has four programs. A compiled language has no counterpart to a script's tables and records, and LLVM turns the other programs of calls and sums into a formula. LuaJIT cannot read `c5` (`//` is newer than its syntax).

## The programs

`b1` to `b7` are the suite Otter's author wrote for Shards 1.x; the `.shs` files are his, unchanged. `b2_insert` is `b2_dict_ops` without the walk at its end. `c1` to `c5` add calls of other shapes. `d`, `e` and `f` were a judge's: programs kept from those who worked on the runtime until a round was measured, then disclosed. The first line of each Lua file says what it does.

**A private set exists.** Four of the last judge's programs are still not disclosed, and are not here. Whoever changes the runtime can see every program in this directory, so being fast on them proves little. New programs are written for a round, and join these after it. No number of the private ones is in the tables.

Do not change a program to avoid a slow operation: fix the operation.

## More programs

`variants.py` writes and times some 140 more for Otter and Lua: the same operations in other sizes, types and shapes, to find what is fast only on the programs above.

```sh
python3 bench/external/variants.py --run --cpu 4 before=PATH after=PATH
```

The `turns_*` ones take turns between work that is put off or kept and what undoes it. With `--at` and binaries of the `run_at` example (`cargo build --release -p otter-lang --example run_at`), those that read an entry by its place run too.
