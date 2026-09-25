# Repository notes

- Build and test arm64 first. Treat `rose` and `x64loader` as reserved directories.
- `core` owns Go and gVisor integration; `workers` owns Android service processes; `a64shim` owns direct native interaction.
- Go may call only the `a64shim` C ABI. Rust/C FFI goes through `a64shim/src/cbinding.rs` and `a64shim/src/binding.rs`.
- Keep gVisor integration patches narrow and separately committed. Implement binfmt and xattr outside the gVisor tree.
- Use upstream systrap message and register layouts. Avoid private replacement protocols.
- Do not publish or push third-party branches without an explicit request.
