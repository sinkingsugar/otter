#!/usr/bin/env bash
# Builds what is beside Otter in the tables and no package manager has:
# Luau's interpreter and wasmi, at fixed versions, into references/ here.
# Needs curl, sha256sum, tar, a C++17 compiler (CXX, g++ by default) and
# this repository's Rust toolchain. README.md says where the others are from.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")"
mkdir -p references

# Luau 0.748, as the crate luau0-src carries it: a file that cannot change.
luau=luau0-src-0.24.1+luau748
sum=ab2f621c6f730cd6bce953ba86144e1c3acd1e7b4f0032bfac14d31ea2c9fb34
if [ ! -d "references/$luau" ]; then
  curl -fsSL -o "references/$luau.crate" "https://static.crates.io/crates/luau0-src/${luau/+/%2B}.crate"
  echo "$sum  references/$luau.crate" | sha256sum -c -
  tar xzf "references/$luau.crate" -C references
fi
source=references/$luau/luau
flags=(-O3 -DNDEBUG -std=c++17)
for part in Common Ast Bytecode Compiler VM; do flags+=("-I$source/$part/include"); done
objects=$(mktemp -d)
trap 'rm -rf "$objects"' EXIT
running=()
for file in "$source"/{Common,Ast,Bytecode,Compiler,VM}/src/*.cpp luau/main.cpp; do
  [ -e "$file" ] || continue
  "${CXX:-g++}" "${flags[@]}" -c "$file" -o "$objects/$(echo "$file" | tr / -).o" &
  running+=($!)
  if [ "${#running[@]}" -ge "${JOBS:-8}" ]; then
    wait "${running[0]}"
    running=("${running[@]:1}")
  fi
done
for pid in "${running[@]}"; do wait "$pid"; done
"${CXX:-g++}" "$objects"/*.o -o references/luau

# wasmi 2.0.6 and its programs, compiled by the toolchain of this repository.
rustup target add wasm32-unknown-unknown
rustc --edition=2024 -O --crate-type=cdylib --target=wasm32-unknown-unknown \
  wasm/programs.rs -o references/programs.wasm
cargo build --release --locked --manifest-path wasm/Cargo.toml --target-dir references/wasmi
cp references/wasmi/release/bench-wasmi references/bench-wasmi

echo "built: references/luau, references/bench-wasmi, references/programs.wasm"
