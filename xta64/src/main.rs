//! 进程入口：Rust 运行库负责启动，随后调用改名后的 Box64 `main`，把真实参数与
//! 环境原样交给兼容层。

use core::ffi::c_char;
use std::{ffi::CString, os::unix::ffi::OsStringExt};

fn main() {
    // Rust 运行库在进入 main 前把 SIGPIPE 设为忽略；Box64 不设置它，旧 C loader
    // 是默认处置。恢复默认处置，保持 x64 管道程序的 SIGPIPE 语义。
    // SAFETY: 只把进程级 SIGPIPE 处置恢复为默认值。
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let arguments: Vec<CString> = std::env::args_os()
        .map(|argument| CString::new(argument.into_vec()).expect("argv 不含 NUL"))
        .collect();
    let mut argv: Vec<*const c_char> = arguments.iter().map(|argument| argument.as_ptr()).collect();
    argv.push(core::ptr::null());
    // SAFETY: `xta64_box64_main` 是 Box64 main.c 改名后的入口，签名由 bindgen 生成；
    // `libc::environ` 是进程的真实环境块。
    let code = unsafe {
        xta64::ffi::entry::xta64_box64_main(
            arguments.len() as i32,
            argv.as_mut_ptr(),
            libc::environ,
        )
    };
    std::process::exit(code);
}
