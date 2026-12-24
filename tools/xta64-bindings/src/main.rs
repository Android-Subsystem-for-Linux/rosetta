//! `/dev/xta64` 与 Box64 的 C 头文件/FFI 检查代码生成（Go 常量已统一收口至 `tools/abi-codegen`）。

use anyhow::{Result, bail};
mod execution;
use std::{env, path::Path};

const USAGE: &str =
    "usage: xta64-bindings header OUTPUT.h [SRC.rs] | ffi EXPORTS.rs SIGNALS.h OUT_DIR";

fn main() -> Result<()> {
    let arguments: Vec<String> = env::args().skip(1).collect();
    match arguments
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["header", output] => execution::header(Path::new(output), None),
        ["header", output, src] => execution::header(Path::new(output), Some(Path::new(src))),
        ["ffi", exports, interop_signals, out_dir] => execution::xta64_ffi(
            Path::new(exports),
            Path::new(interop_signals),
            Path::new(out_dir),
        ),
        _ => bail!(USAGE),
    }
}
