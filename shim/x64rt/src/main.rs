//! x64 Linux 用户态运行时；指令翻译只属于宿主侧 shim。
#[global_allocator]
static GLOBAL_ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[cfg(all(target_arch = "aarch64", target_os = "linux"))]
pub mod abi {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../abi/x64rt.rs"));
}
#[cfg(any(all(target_arch = "aarch64", target_os = "linux"), test))]
mod elf;
#[cfg(all(target_arch = "aarch64", target_os = "linux"))]
mod runtime;

#[cfg(all(target_arch = "aarch64", target_os = "linux"))]
fn main() {
    if let Err(error) = runtime::Rosetta::from_env().and_then(runtime::Rosetta::run) {
        eprintln!("rosetta: {error}");
        std::process::exit(127);
    }
}

#[cfg(not(all(target_arch = "aarch64", target_os = "linux")))]
fn main() {
    eprintln!("rosetta: x64rt requires an AArch64 Linux guest");
    std::process::exit(127);
}
