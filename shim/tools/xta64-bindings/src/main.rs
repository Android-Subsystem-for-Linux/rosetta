//! `/dev/shim` 执行接口的跨语言绑定生成，契约只在 shim/abi/execution.rs 定义：
//! - `header`：经 cbindgen 生成 C 头文件；
//! - `go`：同一 ABI 的尺寸、偏移与常量，供 Sentry 的设备实现使用。
//!
//! Box64 的 wrapper 清单由 xta64 的构建脚本按 wrapper.c 的实际编译命令生成。

use anyhow::{Result, bail};
mod execution;
use std::{env, path::Path};

const USAGE: &str = "usage: xta64-bindings header OUTPUT.h | go OUTPUT.go [--check]";

fn main() -> Result<()> {
    let arguments: Vec<String> = env::args().skip(1).collect();
    match arguments
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["header", output] => execution::header(Path::new(output)),
        ["go", output] => execution::go(Path::new(output), false),
        ["go", output, "--check"] => execution::go(Path::new(output), true),
        _ => bail!(USAGE),
    }
}
