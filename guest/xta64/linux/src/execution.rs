//! `/dev/xta64` 执行映像：进程首次调用 `Run` 时打开设备、按 Box64 已解析的浮点
//! 设置申请支持 x86/x64 的映像并映射。映射在地址空间存续期间有效，fork 的子进程继承。

use asl_abi_shim::{
    EXECUTION_CALL, EXECUTION_CPU_DEFAULT, EXECUTION_CPU_DISABLE_AVX, EXECUTION_ENTER,
    EXECUTION_IMAGE_SIZE, EXECUTION_ISA_X64, EXECUTION_ISA_X86, ExecutionConfig, ExecutionEvent,
    ExecutionNanMode, ExecutionRoundMode, ExecutionStateView, SHIM_PREPARE_EXECUTION,
};
use std::sync::OnceLock;

pub type Entry = unsafe extern "C" fn(*const ExecutionStateView) -> ExecutionEvent;
pub type Call = unsafe extern "C" fn(u64, *const ExecutionStateView) -> ExecutionEvent;

#[derive(Clone, Copy)]
struct Entries {
    enter: Entry,
    call: Call,
}

static ENTRIES: OnceLock<Entries> = OnceLock::new();

fn entries() -> Entries {
    *ENTRIES.get_or_init(|| {
        // SAFETY: 只在首次调用时执行；失败直接终止进程，不发布部分初始化的入口。
        unsafe { prepare() }
    })
}

pub fn entry() -> Entry {
    entries().enter
}

pub fn call() -> Call {
    entries().call
}

unsafe fn prepare() -> Entries {
    // SAFETY: 设备与映像 FD 在本调用内关闭；mmap 的返回值按 shim 的映像契约使用。
    unsafe {
        let device = libc::open(c"/dev/xta64".as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC);
        if device < 0 {
            fail(c"open /dev/xta64");
        }
        // Box64 环境变量编码：fastnan 0=Precise/1=Native，fastround 0=Precise/1=Native/2=IntToFloat；
        // ABI v2 零值即最优默认（0=Native/1=Precise/2=IntToFloat），此处显式映射。
        let nan_mode = if crate::ffi::env_fast_nan() == 0 {
            ExecutionNanMode::Precise as u8
        } else {
            ExecutionNanMode::Native as u8
        };
        let round_mode = match crate::ffi::env_fast_round() {
            0 => ExecutionRoundMode::Precise as u8,
            2 => ExecutionRoundMode::IntegerToFloat as u8,
            _ => ExecutionRoundMode::Native as u8,
        };
        // Linux 默认对齐 Box64：BOX64_DYNAREC_STRONGMEM 默认 0（Relaxed），上游 0..=4 钳位至 0..=3；
        // interop/core.h 默认置 BOX64_AVX=2，仅用户/box64rc 显式设 BOX64_AVX=0 才关闭 AVX 广告。
        let tso_mode = crate::ffi::env_dynarec_strongmem().clamp(0, 3) as u8;
        let cpu_features = if crate::ffi::env_avx() == 0 {
            EXECUTION_CPU_DISABLE_AVX
        } else {
            EXECUTION_CPU_DEFAULT
        };
        let config = ExecutionConfig {
            isa: EXECUTION_ISA_X64 | EXECUTION_ISA_X86,
            nan_mode,
            round_mode,
            tso_mode,
            cpu_features,
            bridge_cache: crate::bridges::cache_address() as u64,
            syscall_map: crate::syscalls::direct_map(),
            ..ExecutionConfig::default()
        };
        let image = libc::ioctl(
            device,
            SHIM_PREPARE_EXECUTION as libc::c_ulong,
            core::ptr::addr_of!(config),
        );
        if image < 0 {
            fail(c"SHIM_PREPARE_EXECUTION");
        }
        libc::close(device);
        let base = libc::mmap(
            core::ptr::null_mut(),
            EXECUTION_IMAGE_SIZE,
            libc::PROT_READ | libc::PROT_EXEC,
            libc::MAP_SHARED,
            image,
            0,
        );
        if base == libc::MAP_FAILED {
            fail(c"mmap execution image");
        }
        libc::close(image);
        Entries {
            enter: core::mem::transmute::<*const u8, Entry>(base.cast::<u8>().add(EXECUTION_ENTER)),
            call: core::mem::transmute::<*const u8, Call>(base.cast::<u8>().add(EXECUTION_CALL)),
        }
    }
}

fn fail(operation: &core::ffi::CStr) -> ! {
    // SAFETY: 仅用于不可恢复的初始化失败；PrintfFtrace 与 abort 都可在此时调用。
    unsafe {
        let error = *libc::__errno_location();
        crate::ffi::box64::PrintfFtrace(
            crate::ffi::LOG_NONE_PREFIX,
            c"xta64: %s: %s\n".as_ptr(),
            operation.as_ptr(),
            libc::strerror(error),
        );
        libc::abort();
    }
}
