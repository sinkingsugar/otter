//! Chooses how the VM's loop goes from one instruction to the next, and
//! warns when a native release build lacks the block alignment this
//! workspace's `.cargo/config.toml` sets: the runtime's measured speed
//! depends on it (docs/runtime-performance-overview.md, lessons 7 and 10),
//! and a host building `otter-core` from its own workspace does not inherit
//! the flags. Cargo shows the warning for path and workspace dependencies.

fn main() {
  println!("cargo:rerun-if-env-changed=CARGO_ENCODED_RUSTFLAGS");
  println!("cargo:rustc-check-cfg=cfg(direct_dispatch)");
  let var = |name| std::env::var(name).unwrap_or_default();
  let native = matches!(var("CARGO_CFG_TARGET_ARCH").as_str(), "aarch64" | "x86_64");
  let flags = var("CARGO_ENCODED_RUSTFLAGS");
  let copies_dispatch = ["tail-dup-pred-size", "tail-dup-succ-size"]
    .iter()
    .all(|flag| flags.contains(flag));
  // One `match` over all instructions: where the compiler was told to copy
  // its jump to the end of each, or would gain nothing from two smaller ones
  // (`vm::code::FIRST`).
  if copies_dispatch || !native {
    println!("cargo:rustc-cfg=direct_dispatch");
  }
  if native && var("PROFILE") == "release" && !flags.contains("align-all-nofallthru-blocks") {
    println!(
      "cargo:warning=otter-core is built without the `-C llvm-args` flags its speed assumes: \
       it depends on code placement without `-align-all-nofallthru-blocks`, and calls and \
       arithmetic are some percent slower without `-tail-dup-pred-size` and \
       `-tail-dup-succ-size`. Copy the [target] entry of otter's .cargo/config.toml into your \
       workspace's (docs/embedding.md)."
    );
  }
}
