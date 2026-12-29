// Runs a wasm32-wasip1 binary (e.g. a test binary built with
// `cargo test --target wasm32-wasip1 --no-run`) under Node's built-in WASI.
// Usage: node scripts/run-wasi.mjs <file.wasm> [args...]
import { readFile } from "node:fs/promises";
import { WASI } from "node:wasi";
import { argv, exit } from "node:process";
import { setFlagsFromString } from "node:v8";

// Node 22's WASI calls are entered by V8's short way, where nothing may
// collect garbage, yet `fd_write` reports the memory it takes, which starts a
// collection when enough is held: the process ends with a segmentation fault,
// at its first line of output if the module is large. The usual way is safe.
setFlagsFromString("--no-turbo-fast-api-calls");

const [file, ...args] = argv.slice(2);
if (!file) {
  console.error("usage: node scripts/run-wasi.mjs <file.wasm> [args...]");
  exit(2);
}
const wasi = new WASI({ version: "preview1", args: [file, ...args], env: {}, returnOnExit: true });
const module = await WebAssembly.compile(await readFile(file));
const instance = await WebAssembly.instantiate(module, wasi.getImportObject());
exit(wasi.start(instance));
