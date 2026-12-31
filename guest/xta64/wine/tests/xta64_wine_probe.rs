//! 轻量级 Linux A64 真机探针（直连 `xta64-wine` 与真实 `/dev/xta64`，不写山寨 PE 加载器）。
//!
//! 覆盖：
//! 1. `xta64::open_prepare_map` 原始 `svc #0` 挂载与 `x18`（TEB）跨 `EXECUTION_ENTER_PACKED` 保留；
//! 2. `EXECUTION_ENTER_PACKED` + `native_code_bitmap` 零拷贝 `NativeTarget` 快退 + 跨界微基准；
//! 3. `ExecutionStateView.doorbell` 协作打断与状态落盘不变量；
//! 4. `xta64::flush_icache_range`（`CTR_EL0` `DC CVAU` + `IC IVAU`）SMC 代码缓存失效；
//! 5. WoW64 `EXECUTION_VIEW_MODE_X86` 的 `FS:[0x18]`、`INT 0x2E` 与 `SegmentLoad`。

use asl_abi_shim::{
    EXECUTION_ENTER, EXECUTION_ENTER_PACKED, EXECUTION_ISA_X64, EXECUTION_ISA_X86,
    EXECUTION_SEG_FS, EXECUTION_VIEW_DISABLE_DIRECT_SYSCALL, EXECUTION_VIEW_MODE_X86,
    EXECUTION_VIEW_VOLATILE_YMM, ExecutionConfig, ExecutionEvent, ExecutionExit,
    ExecutionSegmentLoad, ExecutionStateView, decode_segment_load,
};
use core::{
    ptr,
    sync::atomic::{AtomicU32, Ordering},
};
use std::time::Instant;
use xta64_wine::{
    abi::{Arm64EcThreadState, Wow64ThreadState},
    xta64,
};

type EnterFn = unsafe extern "C" fn(*const ExecutionStateView) -> ExecutionEvent;

const SYS_MMAP: usize = 222;
const SYS_MUNMAP: usize = 215;
const PROT_RW: usize = 3;
const PROT_RWX: usize = 7;
const MAP_PRIVATE_ANON: usize = 0x22;

unsafe fn mmap_anon(hint: usize, len: usize, prot: usize) -> *mut u8 {
    let ret: isize;
    // SAFETY: Linux AArch64 `mmap` 系统调用（MAP_PRIVATE | MAP_ANONYMOUS，fd = -1）。
    unsafe {
        core::arch::asm!(
            "svc #0",
            in("x8") SYS_MMAP,
            inout("x0") hint as isize => ret,
            in("x1") len,
            in("x2") prot,
            in("x3") MAP_PRIVATE_ANON,
            in("x4") (-1isize) as usize,
            in("x5") 0usize,
            options(nostack),
        );
    }
    assert!(ret > 0, "mmap failed: {ret}");
    ret as usize as *mut u8
}

unsafe fn munmap_anon(addr: *mut u8, len: usize) {
    // SAFETY: 与 `mmap_anon` 成对解除映射。
    unsafe {
        core::arch::asm!(
            "svc #0",
            in("x8") SYS_MUNMAP,
            inout("x0") addr as usize => _,
            in("x1") len,
            options(nostack),
        );
    }
}

#[repr(C)]
struct PackedArgs {
    entry: usize,
    view: *const ExecutionStateView,
    pc: u64,
    rflags: u64,
    rax: u64,
    rcx: u64,
    r11: u64,
    teb_val: u64,
}

#[repr(C)]
#[derive(Default)]
struct PackedOut {
    exit: u64,
    detail: u64,
    rax: u64,
    rflags: u64,
    view: u64,
    x18: u64,
}

core::arch::global_asm!(
    r#"
.text
.balign 16
.globl probe_invoke_packed
probe_invoke_packed:
    sub  sp, sp, #176
    stp  x19, x20, [sp, #0]
    stp  x21, x22, [sp, #16]
    stp  x23, x24, [sp, #32]
    stp  x25, x26, [sp, #48]
    stp  x27, x28, [sp, #64]
    stp  x29, x30, [sp, #80]
    stp  x1, x18, [sp, #96]
    stp  d8,  d9,  [sp, #112]
    stp  d10, d11, [sp, #128]
    stp  d12, d13, [sp, #144]
    stp  d14, d15, [sp, #160]
    mov  x16, x0
    ldr  x17, [x16, #0]     // entry
    ldr  x22, [x16, #8]     // view
    ldr  x20, [x16, #16]    // pc
    ldr  x21, [x16, #24]    // rflags
    ldr  x0,  [x16, #32]    // rax
    ldr  x1,  [x16, #40]    // rcx
    ldr  x11, [x16, #48]    // r11
    ldr  x18, [x16, #56]    // teb_val
    blr  x17
    mov  x17, x18
    ldp  x16, x18, [sp, #96]
    stp  x19, x20, [x16, #0]
    stp  x0,  x21, [x16, #16]
    stp  x22, x17, [x16, #32]
    ldp  d8,  d9,  [sp, #112]
    ldp  d10, d11, [sp, #128]
    ldp  d12, d13, [sp, #144]
    ldp  d14, d15, [sp, #160]
    ldp  x19, x20, [sp, #0]
    ldp  x21, x22, [sp, #16]
    ldp  x23, x24, [sp, #32]
    ldp  x25, x26, [sp, #48]
    ldp  x27, x28, [sp, #64]
    ldp  x29, x30, [sp, #80]
    add  sp, sp, #176
    ret
"#
);

unsafe extern "C" {
    fn probe_invoke_packed(args: *const PackedArgs, out: *mut PackedOut);
}

/// 调用 `EXECUTION_ENTER_PACKED`（固定 RAX..R15/PC/RFLAGS 与 `x18` 校验），返回 `(exit, detail, rax, rflags, view_out, x18_out)`。
unsafe fn invoke_packed(
    entry: usize,
    view: *const ExecutionStateView,
    pc: u64,
    rflags: u64,
    rax: u64,
    rcx: u64,
    r11: u64,
    teb_val: u64,
) -> (u64, u64, u64, u64, u64, u64) {
    let args = PackedArgs {
        entry,
        view,
        pc,
        rflags,
        rax,
        rcx,
        r11,
        teb_val,
    };
    let mut out = PackedOut::default();
    // SAFETY: `probe_invoke_packed` 定义于同文件 `global_asm!`，遵循 AAPCS64 保存/恢复全部被调用方寄存器与 `x18`。
    unsafe { probe_invoke_packed(&args, &mut out) };
    (out.exit, out.detail, out.rax, out.rflags, out.view, out.x18)
}

fn main() {
    // 1. 分配稀疏位图与测试代码页；标记 native_page 为原生代码页。
    // SAFETY: 映射匿名测试页，进程退出前统一释放。
    unsafe {
        let bitmap_size = 1usize << 24; // 覆盖至 512 GiB VA 的 4 KiB/bit 位图
        let bitmap = mmap_anon(0, bitmap_size, PROT_RW);
        // 低地址 hint 确保在 39-bit Android 与 48-bit Linux 内核下均落入 512 GiB 位图覆盖范围内。
        let x64_page = mmap_anon(0x3000_0000, 4096, PROT_RWX);
        let native_page = mmap_anon(0x3001_0000, 4096, PROT_RWX);
        let native_pc = native_page as u64;
        assert!(
            ((native_pc >> 15) as usize) < bitmap_size,
            "native_page exceeds probe bitmap range"
        );
        let byte_idx = (native_pc >> 15) as usize;
        let bit_idx = (native_pc >> 12) & 7;
        bitmap.add(byte_idx).write(1u8 << bit_idx);

        // 2. 通过 xta64_wine::xta64 原始 svc #0 挂载 /dev/xta64 执行映像。
        let va_limit = (bitmap_size as u64) << 15;
        let exec_cfg = ExecutionConfig {
            isa: EXECUTION_ISA_X64 | EXECUTION_ISA_X86,
            native_code_bitmap: bitmap as u64,
            native_code_va_limit: va_limit,
            ..ExecutionConfig::default()
        };
        let image =
            xta64::open_prepare_map(&exec_cfg).expect("open_prepare_map(/dev/xta64) failed");
        let enter_packed = image + EXECUTION_ENTER_PACKED;
        let enter_std: EnterFn = core::mem::transmute(image + EXECUTION_ENTER);

        // 构造模拟 TEB（offset 0x30 存自身魔数）。
        let mut fake_teb = [0u64; 16];
        fake_teb[6] = 0x1000_0000; // TEB + 0x30
        let teb_addr = fake_teb.as_ptr() as u64;
        let doorbell = AtomicU32::new(0);

        let mut ec_state = Arm64EcThreadState::default();
        ec_state.init(teb_addr, ptr::addr_of!(doorbell) as u64);
        ec_state.view.flags = EXECUTION_VIEW_VOLATILE_YMM;

        // x64 测试载荷：add rax, rcx; add rax, gs:[0x30]; stc; jmp r11
        let code_v1: [u8; 16] = [
            0x48, 0x01, 0xc8, // add rax, rcx
            0x65, 0x48, 0x03, 0x04, 0x25, 0x30, 0x00, 0x00, 0x00, // add rax, gs:[0x30]
            0xf9, // stc (CF=1)
            0x41, 0xff, 0xe3, // jmp r11
        ];
        ptr::copy_nonoverlapping(code_v1.as_ptr(), x64_page, code_v1.len());
        xta64::flush_icache_range(x64_page.cast(), 64);

        // 3. 验证 EXECUTION_ENTER_PACKED + NativeTarget + GS:[0x30] + x18 保留。
        let (exit, detail, rax, flags, view_out, x18_out) = invoke_packed(
            enter_packed,
            &ec_state.view,
            x64_page as u64,
            0x2,
            0x1234,
            0x5678,
            native_pc,
            teb_addr,
        );
        assert_eq!(exit, ExecutionExit::NativeTarget as u64);
        assert_eq!(detail, native_pc);
        assert_eq!(rax, 0x1234 + 0x5678 + 0x1000_0000);
        assert_ne!(flags & 1, 0, "CF must propagate");
        assert_eq!(view_out, ptr::addr_of!(ec_state.view) as u64);
        assert_eq!(x18_out, teb_addr, "x18 must survive EXECUTION_ENTER_PACKED");

        // 4. 验证 doorbell 协作打断及实时寄存器写回不变量。
        doorbell.store(1, Ordering::Release);
        let (exit, _, _, _, _, _) = invoke_packed(
            enter_packed,
            &ec_state.view,
            x64_page as u64,
            0x2,
            0xdead_beef,
            0x0,
            native_pc,
            teb_addr,
        );
        assert_eq!(exit, ExecutionExit::Retry as u64);
        assert_eq!(ec_state.registers.gpr[0], 0xdead_beef);
        assert_eq!(ec_state.registers.pc, x64_page as u64);
        doorbell.store(0, Ordering::Release);

        // 5. 验证 SMC + xta64::flush_icache_range（IC IVAU）。
        let code_v2: [u8; 8] = [
            0xb8, 0x22, 0x22, 0x22, 0x22, // mov eax, 0x22222222
            0x41, 0xff, 0xe3, // jmp r11
        ];
        ptr::copy_nonoverlapping(code_v2.as_ptr(), x64_page, code_v2.len());
        xta64::flush_icache_range(x64_page.cast(), 64);
        let (exit, _, rax, _, _, _) = invoke_packed(
            enter_packed,
            &ec_state.view,
            x64_page as u64,
            0x2,
            0,
            0,
            native_pc,
            teb_addr,
        );
        assert_eq!(exit, ExecutionExit::NativeTarget as u64);
        assert_eq!(rax, 0x2222_2222);

        // 6. 跨界微基准（10,000 次 packed 往返）。
        let rounds = 10_000u64;
        let t0 = Instant::now();
        for _ in 0..rounds {
            let (e, _, r, _, _, _) = invoke_packed(
                enter_packed,
                &ec_state.view,
                x64_page as u64,
                0x2,
                0,
                0,
                native_pc,
                teb_addr,
            );
            assert_eq!(e, ExecutionExit::NativeTarget as u64);
            assert_eq!(r, 0x2222_2222);
        }
        let elapsed_ns = t0.elapsed().as_nanos();

        // 7. 验证 WoW64 32 位 x86（FS:[0x18]、INT 0x2E 与 SegmentLoad）。
        let x86_page = mmap_anon(0x2000_0000, 4096, PROT_RWX);
        assert!(
            (x86_page as usize) < (1usize << 32),
            "x86_page must be <4 GiB"
        );
        let teb32_page = mmap_anon(0x2001_0000, 4096, PROT_RW);
        assert!(
            (teb32_page as usize) < (1usize << 32),
            "teb32_page must be <4 GiB"
        );
        teb32_page.add(0x18).cast::<u32>().write(0x55aa_1234);

        // mov eax, fs:[0x18]; int 0x2e; mov ax, 0x53; mov fs, ax
        let x86_code: [u8; 14] = [
            0x64, 0xa1, 0x18, 0x00, 0x00, 0x00, // mov eax, fs:[0x18]
            0xcd, 0x2e, // int 0x2e
            0x66, 0xb8, 0x53, 0x00, // mov ax, 0x53
            0x8e, 0xe0, // mov fs, ax
        ];
        ptr::copy_nonoverlapping(x86_code.as_ptr(), x86_page, x86_code.len());
        xta64::flush_icache_range(x86_page.cast(), 64);

        let mut w_state = Wow64ThreadState::default();
        w_state.init(EXECUTION_VIEW_MODE_X86 | EXECUTION_VIEW_DISABLE_DIRECT_SYSCALL);
        w_state.segments.fs = teb32_page as u64;
        w_state.registers.pc = x86_page as u64;

        let ev = enter_std(&w_state.view);
        assert_eq!(ev.exit, ExecutionExit::Interrupt);
        assert_eq!(ev.detail & 0xff, 0x2e);
        assert_eq!(w_state.registers.gpr[0], 0x55aa_1234);
        assert_eq!(w_state.registers.pc, x86_page as u64 + 6);

        w_state.registers.pc = x86_page as u64 + 8;
        let ev = enter_std(&w_state.view);
        assert_eq!(ev.exit, ExecutionExit::SegmentLoad);
        assert_eq!(
            decode_segment_load(ev.detail),
            ExecutionSegmentLoad {
                segment: EXECUTION_SEG_FS,
                selector: 0x53,
                length: 2,
                pop_bytes: 0,
            }
        );
        assert_eq!(w_state.registers.pc, x86_page as u64 + 12);
        assert_eq!(w_state.segments.selectors[EXECUTION_SEG_FS as usize], 0);

        xta64::unmap_image(image);
        munmap_anon(teb32_page, 4096);
        munmap_anon(x86_page, 4096);
        munmap_anon(native_page, 4096);
        munmap_anon(x64_page, 4096);
        munmap_anon(bitmap, bitmap_size);
        println!(
            "xta64 wine probe passed: packed={} rounds ({} ns/roundtrip), doorbell, smc, wow64 ok",
            rounds,
            elapsed_ns / u128::from(rounds)
        );
    }
}
