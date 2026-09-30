//! 变换产物 dump 探针(direct-probes):把固定客体指令序列经 memory::rewrite
//! 翻译出的宿主机器码按十六进制逐条打印,供宿主侧反汇编核对。

use a64shim::binding::{BAD_GUEST_ADDRESS, LOGICAL_SP, RosettaSyscallFrame, Stalker, memory};
use a64shim::cbinding::{capstone_api as cs, gum};
use core::{
    ffi::c_void,
    ptr,
    sync::atomic::{AtomicU64, Ordering},
};

unsafe extern "C" fn dummy_handler(_frame: *mut RosettaSyscallFrame, _user: *mut c_void) {}

// 观察客体访存变换产物所用的代表指令字(取自真实二进制的编码)。
const WORDS: &[(&str, u32)] = &[
    ("str x30,[sp,#-0x30]!", 0xf81d_0ffe),
    ("ldr x0,[sp]", 0xf940_03e0),
    ("ldr x16,[x28,#0x10]", 0xf940_0b90),
    ("ldr x0,[x1,#8]", 0xf940_0420),
    ("str w2,[x3,#4]", 0xb900_0462),
    ("ldr x0,[x1,x2]", 0xf862_6820),
    ("stp x0,x1,[sp,#16]", 0xa901_07e0),
    ("ldp x0,x1,[sp],#16", 0xa8c1_07e0),
    ("ldaxr x27,[x2]", 0xc85f_fc5b),
    ("ld4r {v0.4s-v3.4s},[x10]", 0x4d60_e940),
    ("dc cvau,x11", 0xd50b_7b2b),
];

pub fn run() -> i32 {
    let Some(stalker) = Stalker::new(Some(dummy_handler), ptr::null_mut()) else {
        return -1;
    };
    let state = &*stalker._state;
    // 伪窗口:逻辑 [0, 2^44),宿主基址 0x1000_0000_0000。
    let native_base: u64 = 0x1000_0000_0000;
    state.code_logical_base.store(0, Ordering::Release);
    state.code_native_base.store(native_base, Ordering::Release);
    state.code_mapping_size.store(1u64 << 44, Ordering::Release);
    state.guest_lo.store(0, Ordering::Release);
    state.guest_hi.store(1u64 << 44, Ordering::Release);
    static BAD: AtomicU64 = AtomicU64::new(0);
    BAD_GUEST_ADDRESS.with(|slot| slot.set(ptr::addr_of!(BAD) as u64));
    LOGICAL_SP.with(|slot| slot.set(0x3fff_fff0));
    let mut handle = 0usize;
    if unsafe { cs::cs_open(cs::CS_ARCH_ARM64, cs::CS_MODE_ARM, &mut handle) } != 0 {
        return -2;
    }
    unsafe { cs::cs_option(handle, cs::CS_OPT_DETAIL, cs::CS_OPT_ON) };
    let mut buffer = [0u8; 16384];
    for (name, word) in WORDS {
        let word = *word;
        let bytes = word.to_le_bytes();
        let mut insn: *mut gum::cs_insn = ptr::null_mut();
        let count = unsafe {
            cs::cs_disasm(
                handle,
                bytes.as_ptr(),
                4,
                native_base,
                1,
                &mut insn,
            )
        };
        if count != 1 || insn.is_null() {
            println!("== {name} word={word:#010x}: 解码失败");
            continue;
        }
        let instruction = unsafe { &*insn };
        let detail = unsafe { &*instruction.detail };
        let arm = unsafe { &detail.__bindgen_anon_1.arm64 };
        println!(
            "== {name} word={word:#010x} (capstone id={} op_count={} writeback={})",
            instruction.id, arm.op_count, arm.writeback as u8
        );
        let writer = unsafe { gum::gum_arm64_writer_new(buffer.as_mut_ptr().cast()) };
        if writer.is_null() {
            unsafe { cs::cs_free(insn, 1) };
            return -3;
        }
        let mut run = memory::RunState::default();
        let translated = unsafe { memory::rewrite(writer, state, instruction, word, &mut run) };
        if !translated {
            println!("  (原样保留)");
        }
        run.flush(writer);
        unsafe {
            gum::gum_arm64_writer_flush(writer);
            let len = gum::gum_arm64_writer_offset(writer);
            // 直接用 capstone 反汇编产物,边翻译边可读。
            let mut out_insn: *mut gum::cs_insn = ptr::null_mut();
            let n = cs::cs_disasm(
                handle,
                buffer.as_ptr(),
                len as usize,
                0,
                0,
                &mut out_insn,
            );
            for i in 0..n {
                let oi = &*out_insn.add(i);
                let mnemonic = core::ffi::CStr::from_ptr(oi.mnemonic.as_ptr()).to_string_lossy();
                let ops = core::ffi::CStr::from_ptr(oi.op_str.as_ptr()).to_string_lossy();
                println!("  {:04x}: {} {}", oi.address, mnemonic, ops);
            }
            if n != 0 {
                cs::cs_free(out_insn, n);
            }
            gum::gum_arm64_writer_unref(writer);
            cs::cs_free(insn, 1);
        }
    }
    unsafe { cs::cs_close(&mut handle) };
    0
}

// 块模式:一个基本块内的客体指令序列,经与正式 transform 相同的 run 管理翻译,
// 报告整块产物与逐条变换墙钟耗时。
const BLOCK_WORDS: &[u32] = &[
    0xd101_03ff, // sub sp,sp,#64
    0xd280_0161, // mov x1,#11
    0xf900_03e1, // str x1,[sp]
    0xd280_02c2, // mov x2,#22
    0xf900_07e2, // str x2,[sp,#8]
    0xf940_03e0, // ldr x0,[sp]
    0xf940_07e3, // ldr x3,[sp,#8]
    0x8b03_0000, // add x0,x0,x3
    0xd280_0ba8, // mov x8,#93
    0xd400_0001, // svc #0
];

pub fn run_block() -> i32 {
    let Some(stalker) = Stalker::new(Some(dummy_handler), ptr::null_mut()) else {
        return -1;
    };
    let state = &*stalker._state;
    let native_base: u64 = 0x1000_0000_0000;
    state.code_logical_base.store(0, Ordering::Release);
    state.code_native_base.store(native_base, Ordering::Release);
    state.code_mapping_size.store(1u64 << 44, Ordering::Release);
    state.guest_lo.store(0, Ordering::Release);
    state.guest_hi.store(1u64 << 44, Ordering::Release);
    static BAD: AtomicU64 = AtomicU64::new(0);
    BAD_GUEST_ADDRESS.with(|slot| slot.set(ptr::addr_of!(BAD) as u64));
    LOGICAL_SP.with(|slot| slot.set(0x3fff_fff0));
    let mut handle = 0usize;
    if unsafe { cs::cs_open(cs::CS_ARCH_ARM64, cs::CS_MODE_ARM, &mut handle) } != 0 {
        return -2;
    }
    unsafe { cs::cs_option(handle, cs::CS_OPT_DETAIL, cs::CS_OPT_ON) };
    #[repr(align(16))]
    struct Buf([u8; 65536]);
    let mut buffer = Box::new(Buf([0u8; 65536]));
    let writer = unsafe { gum::gum_arm64_writer_new(buffer.0.as_mut_ptr().cast()) };
    if writer.is_null() {
        return -3;
    }
    let mut run = memory::RunState::default();
    for (i, word) in BLOCK_WORDS.iter().enumerate() {
        let bytes = word.to_le_bytes();
        let mut insn: *mut gum::cs_insn = ptr::null_mut();
        let count = unsafe {
            cs::cs_disasm(handle, bytes.as_ptr(), 4, native_base + (i * 4) as u64, 1, &mut insn)
        };
        if count != 1 || insn.is_null() {
            println!("块[{i}] word={word:#010x}: 解码失败");
            continue;
        }
        let instruction = unsafe { &*insn };
        let start = std::time::Instant::now();
        let translated = unsafe { memory::rewrite(writer, state, instruction, *word, &mut run) };
        let cost = start.elapsed();
        if !translated {
            // 复刻正式 loop 的 verbatim 路径:run 激活时非白名单先 flush
            if run.is_active() && !memory::verbatim_run_safe(*word, run.base()) {
                run.flush(writer);
            }
            unsafe {
                gum::gum_arm64_writer_put_instruction(writer, *word)
            };
            println!("块[{i}] word={word:#010x} 原样 ({cost:?})");
        } else {
            println!("块[{i}] word={word:#010x} 已变换 ({cost:?})");
        }
        unsafe { cs::cs_free(insn, 1) };
    }
    run.flush(writer);
    unsafe {
        gum::gum_arm64_writer_flush(writer);
        let len = gum::gum_arm64_writer_offset(writer);
        println!("块产物 {len} 字节:");
        for off in (0..len).step_by(4) {
            let w = u32::from_le_bytes(buffer.0[off as usize..off as usize + 4].try_into().unwrap());
            let mut insn: *mut gum::cs_insn = ptr::null_mut();
            let n = cs::cs_disasm(handle, buffer.0[off as usize..off as usize + 4].as_ptr(), 4, off as u64, 1, &mut insn);
            if n == 1 && !insn.is_null() {
                let oi = &*insn;
                let mnemonic = core::ffi::CStr::from_ptr(oi.mnemonic.as_ptr()).to_string_lossy();
                let ops = core::ffi::CStr::from_ptr(oi.op_str.as_ptr()).to_string_lossy();
                println!("  {off:04x}: {w:#010x}  {mnemonic} {ops}");
                cs::cs_free(insn, 1);
            } else {
                println!("  {off:04x}: {w:#010x}  (数据)");
            }
        }
        gum::gum_arm64_writer_unref(writer);
        cs::cs_close(&mut handle);
    }
    0
}

/// 临时复现(P0):真实 fault 块 adrp+ldr q0[base,#0x330] 的翻译产物。
const F128_WORDS: &[u32] = &[
    0xd0ff_fcc8, // adrp x8, 0x201000(相对自身 pc)
    0x3dc0_cd00, // ldr q0, [x8, #0x330]
    0x9101_c3ff, // add sp, sp, #0x70
    0xd65f_03c0, // ret
];

/// 任务 3 复现块:ld1 4 寄存器 + 两个 st1 立即数写回(考察 run 的
/// 写回延续)。
const SIMD_RUN_WORDS: &[u32] = &[
    0xd288_0009, // movz x9,#0x4000
    0x4c40_2920, // ld1 {v0.4s-v3.4s},[x9]
    0x4ea1_8400, // add v0.4s,v0.4s,v1.4s
    0x4ea3_8442, // add v2.4s,v2.4s,v3.4s
    0x4c9f_7920, // st1 {v0.4s},[x9],#16
    0x4c9f_7922, // st1 {v2.4s},[x9],#16
    0xaa09_03e0, // mov x0,x9
    0xd65f_03c0, // ret
];

pub fn run_f128_repro() -> i32 {
    let rc = dump_block("f128", F128_WORDS);
    let rc2 = dump_block("simd-run", SIMD_RUN_WORDS);
    if rc != 0 { rc } else { rc2 }
}

fn dump_block(tag: &str, words: &[u32]) -> i32 {
    let Some(stalker) = Stalker::new(Some(dummy_handler), ptr::null_mut()) else {
        return -1;
    };
    let state = &*stalker._state;
    let native_base: u64 = 0x1000_0000_0000;
    state.code_logical_base.store(0, Ordering::Release);
    state.code_native_base.store(native_base, Ordering::Release);
    state.code_mapping_size.store(1u64 << 44, Ordering::Release);
    state.guest_lo.store(0, Ordering::Release);
    state.guest_hi.store(1u64 << 44, Ordering::Release);
    static BAD: AtomicU64 = AtomicU64::new(0);
    BAD_GUEST_ADDRESS.with(|slot| slot.set(ptr::addr_of!(BAD) as u64));
    LOGICAL_SP.with(|slot| slot.set(0x3fff_fff0));
    let mut handle = 0usize;
    if unsafe { cs::cs_open(cs::CS_ARCH_ARM64, cs::CS_MODE_ARM, &mut handle) } != 0 {
        return -2;
    }
    unsafe { cs::cs_option(handle, cs::CS_OPT_DETAIL, cs::CS_OPT_ON) };
    #[repr(align(16))]
    struct Buf([u8; 65536]);
    let mut buffer = Box::new(Buf([0u8; 65536]));
    let writer = unsafe { gum::gum_arm64_writer_new(buffer.0.as_mut_ptr().cast()) };
    if writer.is_null() {
        return -3;
    }
    let mut run = memory::RunState::default();
    for (i, word) in words.iter().enumerate() {
        let bytes = word.to_le_bytes();
        let mut insn: *mut gum::cs_insn = ptr::null_mut();
        let count = unsafe {
            cs::cs_disasm(handle, bytes.as_ptr(), 4, native_base + (i * 4) as u64, 1, &mut insn)
        };
        if count != 1 || insn.is_null() {
            println!("{tag}块[{i}] word={word:#010x}: 解码失败");
            continue;
        }
        let instruction = unsafe { &*insn };
        let translated = unsafe { memory::rewrite(writer, state, instruction, *word, &mut run) };
        if !translated {
            if run.is_active() && !memory::verbatim_run_safe(*word, run.base()) {
                run.flush(writer);
            }
            unsafe { gum::gum_arm64_writer_put_instruction(writer, *word) };
            println!("{tag}块[{i}] word={word:#010x} 原样");
        } else {
            println!("{tag}块[{i}] word={word:#010x} 已变换");
        }
        unsafe { cs::cs_free(insn, 1) };
    }
    run.flush(writer);
    unsafe {
        gum::gum_arm64_writer_flush(writer);
        let len = gum::gum_arm64_writer_offset(writer);
        println!("{tag}块产物 {len} 字节:");
        for off in (0..len).step_by(4) {
            let w = u32::from_le_bytes(buffer.0[off as usize..off as usize + 4].try_into().unwrap());
            let mut insn: *mut gum::cs_insn = ptr::null_mut();
            let n = cs::cs_disasm(handle, buffer.0[off as usize..off as usize + 4].as_ptr(), 4, off as u64, 1, &mut insn);
            if n == 1 && !insn.is_null() {
                let oi = &*insn;
                let mnemonic = core::ffi::CStr::from_ptr(oi.mnemonic.as_ptr()).to_string_lossy();
                let ops = core::ffi::CStr::from_ptr(oi.op_str.as_ptr()).to_string_lossy();
                println!("  {off:04x}: {w:#010x}  {mnemonic} {ops}");
                cs::cs_free(insn, 1);
            } else {
                println!("  {off:04x}: {w:#010x}  (数据)");
            }
        }
        gum::gum_arm64_writer_unref(writer);
        cs::cs_close(&mut handle);
    }
    0
}

// ---------------- 执行级验证 ----------------
//
// dump 只证明产物"长得像";执行级验证把翻译产物拷进可执行页,以受控
// 现场真实运行,再核对客体寄存器与客体内存的最终状态——O4a 那类运行时
// 缺陷只有这一层能逮住。客体访存落在 GUEST_MEM 窗口内:guest_lo=0 且
// 大小为 2 的幂,因此走的正是 O1 的 lsr 快速边界检查路径。

const GUEST_MEM_SHIFT: u32 = 22;
const GUEST_MEM_SIZE: usize = 1 << GUEST_MEM_SHIFT;
const GUEST_SP_INIT: u64 = (GUEST_MEM_SIZE - 4096) as u64;

#[repr(align(65536))]
struct GuestMem(core::cell::UnsafeCell<[u8; GUEST_MEM_SIZE]>);
unsafe impl Sync for GuestMem {}
static GUEST_MEM: GuestMem = GuestMem(core::cell::UnsafeCell::new([0; GUEST_MEM_SIZE]));

/// 以受控现场跳进翻译产物执行;产物末尾的客体 `ret` 经 lr 回到这里,
/// 把客体 x0..x7 写入 results 后恢复宿主现场正常返回。x18 全程不碰。
#[unsafe(naked)]
unsafe extern "C" fn exec_block(_block: *const c_void, _results: *mut u64) {
    core::arch::naked_asm!(
        // 保存宿主被调用者寄存器(客体代码会把它们当客体寄存器随意改写)
        "stp x29, lr, [sp, #-16]!",
        "stp x19, x20, [sp, #-16]!",
        "stp x21, x22, [sp, #-16]!",
        "stp x23, x24, [sp, #-16]!",
        "stp x25, x26, [sp, #-16]!",
        "stp x27, x28, [sp, #-16]!",
        "stp x1, xzr, [sp, #-16]!", // results 指针留栈
        "mov x9, x0",               // x9 = 翻译产物入口
        // 客体通用寄存器确定性清零;x16/x17 是产物自管的暂存器,无须预置
        "mov x0, xzr",
        "mov x1, xzr",
        "mov x2, xzr",
        "mov x3, xzr",
        "mov x4, xzr",
        "mov x5, xzr",
        "mov x6, xzr",
        "mov x7, xzr",
        "mov x8, xzr",
        "mov x10, xzr",
        "mov x11, xzr",
        "mov x12, xzr",
        "mov x13, xzr",
        "mov x14, xzr",
        "mov x15, xzr",
        "mov x17, xzr",
        "mov x19, xzr",
        "mov x20, xzr",
        "mov x21, xzr",
        "mov x22, xzr",
        "mov x23, xzr",
        "mov x24, xzr",
        "mov x25, xzr",
        "mov x26, xzr",
        "mov x27, xzr",
        "mov x28, xzr",
        "adr lr, 8f", // 客体 ret 的返回点
        "br x9",
        "8:",
        "ldp x9, xzr, [sp], #16", // 取回 results 指针
        "stp x0, x1, [x9]",
        "stp x2, x3, [x9, #16]",
        "stp x4, x5, [x9, #32]",
        "stp x6, x7, [x9, #48]",
        "ldp x27, x28, [sp], #16",
        "ldp x25, x26, [sp], #16",
        "ldp x23, x24, [sp], #16",
        "ldp x21, x22, [sp], #16",
        "ldp x19, x20, [sp], #16",
        "ldp x29, lr, [sp], #16",
        "ret",
    );
}

struct ExecCase {
    name: &'static str,
    words: &'static [u32],
    /// (results 下标, 期望客体寄存器值);下标 i 对应客体 xi。
    expect_regs: &'static [(usize, u64)],
    /// (客体内存偏移, 期望 u64)。
    expect_mem: &'static [(u64, u64)],
    /// 执行前预置的客体内存(偏移, 值)。
    preset_mem: &'static [(u64, u64)],
}

const CASE1_SP: u64 = GUEST_SP_INIT - 64;
const CASE2_SP: u64 = GUEST_SP_INIT - 48;

const EXEC_CASES: &[ExecCase] = &[
    ExecCase {
        name: "sp 相对访存与算式(memrun 语义)",
        words: &[
            0xd101_03ff, // sub sp,sp,#64
            0xd280_0161, // mov x1,#11
            0xf900_03e1, // str x1,[sp]
            0xd280_02c2, // mov x2,#22
            0xf900_07e2, // str x2,[sp,#8]
            0xf940_03e0, // ldr x0,[sp]
            0xf940_07e3, // ldr x3,[sp,#8]
            0x8b03_0000, // add x0,x0,x3
            0xd65f_03c0, // ret
        ],
        expect_regs: &[(0, 33), (1, 11), (2, 22), (3, 22)],
        expect_mem: &[(CASE1_SP, 11), (CASE1_SP + 8, 22)],
        preset_mem: &[],
    },
    ExecCase {
        name: "stp/ldp 成对访存",
        words: &[
            0xd100_c3ff, // sub sp,sp,#48
            0xd280_00a0, // mov x0,#5
            0xd280_00c1, // mov x1,#6
            0xa901_07e0, // stp x0,x1,[sp,#16]
            0xd280_0000, // mov x0,#0
            0xd280_0021, // mov x1,#1
            0xa941_0fe2, // ldp x2,x3,[sp,#16]
            0x8b03_0040, // add x0,x2,x3
            0xd65f_03c0, // ret
        ],
        expect_regs: &[(0, 11), (2, 5), (3, 6)],
        expect_mem: &[(CASE2_SP + 16, 5), (CASE2_SP + 24, 6)],
        preset_mem: &[],
    },
    ExecCase {
        name: "寄存器偏移与 32 位访存(含非对齐)",
        words: &[
            0xd280_0401, // mov x1,#0x20
            0xd280_0122, // mov x2,#9
            0xb822_6822, // str w2,[x1,x2]   ; 客体内存[0x29..0x2d] = 9
            0xd280_0403, // mov x3,#0x20
            0xd280_0124, // mov x4,#9
            0xb864_6865, // ldr w5,[x3,x4]
            0x8b02_00a0, // add x0,x5,x2     ; 9+9
            0xd65f_03c0, // ret
        ],
        expect_regs: &[(0, 18), (1, 0x20), (2, 9), (5, 9)],
        // 0x29 处 32 位写入 9,高 4 字节保持 0,按 u64 读回仍是 9。
        expect_mem: &[(0x29, 9)],
        preset_mem: &[],
    },
    ExecCase {
        // 客体在 run 中途使用 x16:白名单拒绝 → flush → 客体看到原值。
        name: "客体 x16 使用打断 run",
        words: &[
            0xd280_1001, // mov x1,#0x80
            0xd280_00a2, // mov x2,#5
            0xf900_0022, // str x2,[x1]        ; run 建立
            0xd280_0c90, // mov x16,#100       ; 写 x16 → flush
            0xf900_0422, // str x2,[x1,#8]     ; 新 run 建立
            0xd280_0063, // mov x3,#3          ; 白名单穿过
            0x8b02_0200, // add x0,x16,x2      ; 读 x16 → flush 后执行
            0xd65f_03c0, // ret
        ],
        expect_regs: &[(0, 105), (2, 5), (3, 3)],
        expect_mem: &[(0x80, 5), (0x88, 5)],
        preset_mem: &[],
    },
    ExecCase {
        name: "基址寄存器改写结束 run",
        words: &[
            0xd280_2001, // mov x1,#0x100
            0xd280_00e2, // mov x2,#7
            0xf900_0022, // str x2,[x1]        ; run 建立
            0x9100_2021, // add x1,x1,#8       ; 写基址 → flush
            0xf900_0022, // str x2,[x1]        ; 新 run(B=0x108)
            0xf940_0020, // ldr x0,[x1]        ; 成员(区间覆盖)
            0xd65f_03c0, // ret
        ],
        expect_regs: &[(0, 7), (1, 0x108)],
        expect_mem: &[(0x100, 7), (0x108, 7)],
        preset_mem: &[],
    },
    ExecCase {
        name: "负偏移成员(ldur/stur)",
        words: &[
            0xd280_4001, // mov x1,#0x200
            0xd280_0122, // mov x2,#9
            0xd280_00e3, // mov x3,#7
            0xf900_0022, // str x2,[x1]        ; run 建立
            0xb81f_c023, // stur w3,[x1,#-4]   ; 成员(向下扩展)
            0xf85f_8020, // ldur x0,[x1,#-8]   ; 成员(继续向下扩展)
            0xd65f_03c0, // ret
        ],
        // [0x1f8..0x200) 高 4 字节是 7,低 4 字节是 0;u64 读 [0x1fc] 会跨入
        // 0x200 处的 9:0x1fc..0x200 = 7,0x200..0x204 = 9 的低半。
        expect_regs: &[(0, 0x7_0000_0000), (2, 9), (3, 7)],
        expect_mem: &[(0x200, 9), (0x1fc, 0x9_0000_0007)],
        preset_mem: &[],
    },
    ExecCase {
        // ldr x1,[x1]:加载覆盖基址,run 必须当即结束;x1 新值参与后续。
        name: "加载进基址寄存器",
        words: &[
            0xd280_2001, // mov x1,#0x100
            0xd280_1102, // mov x2,#0x88
            0xf900_0022, // str x2,[x1]        ; run 建立;mem[0x100]=0x88
            0xd280_4003, // mov x3,#0x200
            0xf900_0423, // str x3,[x1,#8]     ; 成员;mem[0x108]=0x200
            0xf940_0021, // ldr x1,[x1]        ; 成员 kills_base → flush;x1=0x88
            0xf900_0022, // str x2,[x1]        ; 新 run(B=0x88);mem[0x88]=0x88
            0xf940_0020, // ldr x0,[x1]        ; 成员;x0=0x88
            0xd65f_03c0, // ret
        ],
        expect_regs: &[(0, 0x88), (1, 0x88), (2, 0x88), (3, 0x200)],
        expect_mem: &[(0x100, 0x88), (0x108, 0x200), (0x88, 0x88)],
        preset_mem: &[],
    },
    ExecCase {
        // 前索引建立 run,后索引做成员:钉住点随写回移动。
        name: "前/后索引写回 run",
        words: &[
            0xd280_6001, // mov x1,#0x300
            0xd280_0162, // mov x2,#11
            0xf81f_8c22, // str x2,[x1,#-8]!   ; run 建立;x1=0x2f8,mem=11
            0xd280_02c2, // mov x2,#22
            0xf800_8422, // str x2,[x1],#8     ; 写回成员;mem[0x2f8]=22,x1=0x300
            0xf85f_8020, // ldur x0,[x1,#-8]   ; 成员;x0=22
            0xd65f_03c0, // ret
        ],
        expect_regs: &[(0, 22), (1, 0x300), (2, 22)],
        expect_mem: &[(0x2f8, 22)],
        preset_mem: &[],
    },
    ExecCase {
        // 函数序言/尾声模式:stp 前索引 + ldp 后索引,同一基址。
        name: "成对写回 run(序言模式)",
        words: &[
            0xd280_8001, // mov x1,#0x400
            0xd280_00a2, // mov x2,#5
            0xd280_00c3, // mov x3,#6
            0xa9bf_0c22, // stp x2,x3,[x1,#-16]!  ; run 建立;x1=0x3f0
            0xa8c1_1424, // ldp x4,x5,[x1],#16    ; 写回成员;x4=5,x5=6,x1=0x400
            0x8b05_0080, // add x0,x4,x5
            0xd65f_03c0, // ret
        ],
        expect_regs: &[(0, 11), (1, 0x400), (4, 5), (5, 6)],
        expect_mem: &[(0x3f0, 5), (0x3f8, 6)],
        preset_mem: &[],
    },
    ExecCase {
        // memcpy 内层模式:向量成对后索引写回 + 同基址回读。
        name: "向量成对写回 run(memcpy 模式)",
        words: &[
            0xd280_a002, // mov x2,#0x500
            0xd282_2443, // mov x3,#0x1122
            0xf900_0043, // str x3,[x2]         ; run 建立
            0xf900_0443, // str x3,[x2,#8]      ; 成员
            0xacc0_8440, // ldp q0,q1,[x2],#16  ; 写回成员;x2=0x510
            0xad00_0440, // stp q0,q1,[x2]      ; 成员;复制到 0x510
            0xf85f_0040, // ldur x0,[x2,#-16]   ; 成员;x0=mem[0x500]
            0xd65f_03c0, // ret
        ],
        expect_regs: &[(0, 0x1122), (2, 0x510), (3, 0x1122)],
        expect_mem: &[(0x510, 0x1122), (0x518, 0x1122)],
        preset_mem: &[],
    },
    ExecCase {
        // HWCAP 暴露后客体经 libgcc outline atomics 走 LSE:cas/ldadd 翻译验证。
        name: "LSE 原子(casal/ldaddal)",
        words: &[
            0xd280_6001, // mov x1,#0x300
            0xd280_0c82, // mov x2,#100
            0xf900_0022, // str x2,[x1]         ; mem=100
            0xf940_0020, // ldr x0,[x1]         ; cur
            0x9100_0403, // add x3,x0,#1        ; cur+1
            0xc8e0_fc23, // casal x0,x3,[x1]    ; x0=old(100), mem=101
            0xf940_0024, // ldr x4,[x1]         ; 101
            0xd280_00e5, // mov x5,#7
            0xf8e5_0026, // ldaddal x5,x6,[x1]  ; x6=old(101), mem=108
            0xf940_0027, // ldr x7,[x1]         ; 108
            0xd65f_03c0, // ret
        ],
        expect_regs: &[(0, 100), (4, 101), (6, 101), (7, 108)],
        expect_mem: &[(0x300, 108)],
        preset_mem: &[],
    },
    ExecCase {
        // box64 dynarec 为 SSE 高位搬移发出 ld1/st1 单通道结构:元素到单通道的
        // 读写与通道索引必须原样正确。
        name: "单元素结构到单通道(ld1/st1 lane)",
        words: &[
            0xd280_8001, // mov x1,#0x400
            0xd282_4682, // mov x2,#0x1234
            0xf900_0022, // str x2,[x1]
            0xf900_0422, // str x2,[x1,#8]
            0x4d40_8422, // ld1 {v2.d}[1],[x1]  ; v2.d[1]=0x1234
            0x4e18_3c43, // mov x3,v2.d[1]      ; x3=0x1234
            0x4d40_8423, // ld1 {v3.d}[1],[x1]  ; v3.d[1]=0x1234
            0x4e18_3c64, // mov x4,v3.d[1]      ; x4=0x1234
            0x9100_4027, // add x7,x1,#16
            0x4d00_00e2, // st1 {v2.b}[8],[x7]  ; mem[0x410]=v2.b[8]=0x34
            0x0d40_0ce5, // ld1 {v5.b}[3],[x7]  ; v5.b[3]=0x34
            0x0e07_3ca6, // umov w6,v5.b[3]     ; w6=0x34
            0xd65f_03c0, // ret
        ],
        expect_regs: &[(3, 0x1234), (4, 0x1234), (6, 0x34)],
        expect_mem: &[(0x410, 0x34)],
        preset_mem: &[],
    },
    ExecCase {
        name: "ld1/st1 结构化向量的 run 摊销(任务 3)",
        preset_mem: &[
            (0x4000, 1 | (2 << 32)),
            (0x4008, 3 | (4 << 32)),
            (0x4010, 10 | (20 << 32)),
            (0x4018, 30 | (40 << 32)),
            (0x4020, 100 | (200 << 32)),
            (0x4028, 300 | (400 << 32)),
            (0x4030, 1000 | (2000 << 32)),
            (0x4038, 3000 | (4000 << 32)),
        ],
        words: &[
            0xd288_0009, // movz x9,#0x4000(客体缓冲 0x4000)
            0x4c40_2920, // ld1 {v0.4s-v3.4s},[x9]
            0x4ea1_8400, // add v0.4s,v0.4s,v1.4s
            0x4ea3_8442, // add v2.4s,v2.4s,v3.4s
            0x4c9f_7920, // st1 {v0.4s},[x9],#16
            0x4c9f_7922, // st1 {v2.4s},[x9],#16
            0xaa09_03e0, // mov x0,x9(写回结果外带)
            0xd65f_03c0, // ret
        ],
        expect_regs: &[(0, 0x4020)],
        expect_mem: &[
            (0x4000, 11 | (22 << 32)),
            (0x4008, 33 | (44 << 32)),
            (0x4010, 1100 | (2200 << 32)),
            (0x4018, 3300 | (4400 << 32)),
        ],
    },

];

pub fn run_exec() -> i32 {
    let Some(stalker) = Stalker::new(Some(dummy_handler), ptr::null_mut()) else {
        return -1;
    };
    let state = &*stalker._state;
    let guest_base = GUEST_MEM.0.get() as u64;
    state.code_logical_base.store(0, Ordering::Release);
    state.code_native_base.store(guest_base, Ordering::Release);
    state
        .code_mapping_size
        .store(GUEST_MEM_SIZE as u64, Ordering::Release);
    state.guest_lo.store(0, Ordering::Release);
    state
        .guest_hi
        .store(GUEST_MEM_SIZE as u64, Ordering::Release);
    static BAD: AtomicU64 = AtomicU64::new(0);
    BAD_GUEST_ADDRESS.with(|slot| slot.set(ptr::addr_of!(BAD) as u64));
    LOGICAL_SP.with(|slot| slot.set(GUEST_SP_INIT));

    let page = unsafe {
        libc::mmap(
            ptr::null_mut(),
            4096,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    if page == libc::MAP_FAILED {
        println!("执行页 mmap 失败");
        return -4;
    }
    let mut handle = 0usize;
    if unsafe { cs::cs_open(cs::CS_ARCH_ARM64, cs::CS_MODE_ARM, &mut handle) } != 0 {
        unsafe { libc::munmap(page, 4096) };
        return -2;
    }
    unsafe { cs::cs_option(handle, cs::CS_OPT_DETAIL, cs::CS_OPT_ON) };

    #[repr(align(16))]
    struct Stage([u8; 16384]);
    let mut stage = Box::new(Stage([0u8; 16384]));
    let mut failures = 0i32;

    for case in EXEC_CASES {
        println!("== 执行用例: {}", case.name);
        let writer = unsafe { gum::gum_arm64_writer_new(stage.0.as_mut_ptr().cast()) };
        if writer.is_null() {
            failures += 1;
            continue;
        }
        let mut case_failed = false;
        let mut translated_len = 0usize;
        let mut run = memory::RunState::default();
        for (i, word) in case.words.iter().enumerate() {
            let bytes = word.to_le_bytes();
            let mut insn: *mut gum::cs_insn = ptr::null_mut();
            let count = unsafe {
                cs::cs_disasm(handle, bytes.as_ptr(), 4, guest_base + (i * 4) as u64, 1, &mut insn)
            };
            if count != 1 || insn.is_null() {
                println!("  [{i}] word={word:#010x}: 客体解码失败");
                case_failed = true;
                continue;
            }
            let instruction = unsafe { &*insn };
            // 打印 capstone 认可的输入反汇编,防手工编码与注释漂移。
            let mnemonic =
                unsafe { core::ffi::CStr::from_ptr(instruction.mnemonic.as_ptr()) }.to_string_lossy();
            let ops =
                unsafe { core::ffi::CStr::from_ptr(instruction.op_str.as_ptr()) }.to_string_lossy();
            let translated =
                unsafe { memory::rewrite(writer, state, instruction, *word, &mut run) };
            if !translated {
                if run.is_active() && !memory::verbatim_run_safe(*word, run.base()) {
                    run.flush(writer);
                }
                unsafe { gum::gum_arm64_writer_put_instruction(writer, *word) };
            }
            println!(
                "  [{i}] {word:#010x} {mnemonic} {ops}{}",
                if translated { "  (变换)" } else { "" }
            );
            unsafe { cs::cs_free(insn, 1) };
        }
        run.flush(writer);
        unsafe {
            gum::gum_arm64_writer_flush(writer);
            let len = gum::gum_arm64_writer_offset(writer) as usize;
            translated_len = len;
            gum::gum_arm64_writer_unref(writer);
            ptr::copy_nonoverlapping(stage.0.as_ptr(), page.cast::<u8>(), len);
            if libc::mprotect(page, 4096, libc::PROT_READ | libc::PROT_EXEC) != 0 {
                println!("  执行页 mprotect RX 失败");
                failures += 1;
                continue;
            }
            gum::gum_clear_cache(page, len as u64);
            // 每个用例前清客体栈区并复位逻辑 SP,保证确定性。
            ptr::write_bytes(
                GUEST_MEM.0.get().cast::<u8>().add(GUEST_MEM_SIZE - 8192),
                0,
                8192,
            );
            LOGICAL_SP.with(|slot| slot.set(GUEST_SP_INIT));
            {
                let mut off = 0usize;
                println!("  翻译产物(共 {} 字节):", translated_len);
                while off < translated_len {
                    let w = u32::from_le_bytes(stage.0[off..off + 4].try_into().unwrap());
                    let mut insn: *mut gum::cs_insn = ptr::null_mut();
                    let n = cs::cs_disasm(handle, stage.0[off..off + 4].as_ptr(), 4, off as u64, 1, &mut insn);
                    if n == 1 && !insn.is_null() {
                        let oi = &*insn;
                        println!("    {off:04x}: {w:#010x}  {} {}",
                            core::ffi::CStr::from_ptr(oi.mnemonic.as_ptr()).to_string_lossy(),
                            core::ffi::CStr::from_ptr(oi.op_str.as_ptr()).to_string_lossy());
                        cs::cs_free(insn, 1);
                    } else {
                        println!("    {off:04x}: {w:#010x}  (数据)");
                    }
                    off += 4;
                }
            }
            if !case_failed {
                for &(off, val) in case.preset_mem {
                    ptr::write_unaligned(
                        GUEST_MEM.0.get().cast::<u8>().add(off as usize).cast::<u64>(),
                        val,
                    );
                }
                let mut results = [u64::MAX; 8];
                exec_block(page, results.as_mut_ptr());
                for &(idx, want) in case.expect_regs {
                    let got = results[idx];
                    if got != want {
                        println!("  ✗ 客体 x{idx}: 期望 {want:#x}, 实际 {got:#x}");
                        case_failed = true;
                    }
                }
                for &(off, want) in case.expect_mem {
                    let got = ptr::read_unaligned(
                        GUEST_MEM.0.get().cast::<u8>().add(off as usize).cast::<u64>(),
                    );
                    if got != want {
                        println!("  ✗ 客体内存[{off:#x}]: 期望 {want:#x}, 实际 {got:#x}");
                        case_failed = true;
                    }
                }
            }
            // 微基准:同一翻译产物反复执行的墙钟/次;ROSETTA_DISABLE_RUN=1
            // 时同一二进制给出摊销前基线,二者之差即 run 摊销收益。
            if !case_failed {
                let iters = 100_000u32;
                let mut results = [0u64; 8];
                let t0 = std::time::Instant::now();
                for _ in 0..iters {
                    LOGICAL_SP.with(|slot| slot.set(GUEST_SP_INIT));
                    exec_block(page, results.as_mut_ptr());
                }
                let per = t0.elapsed().as_nanos() as f64 / f64::from(iters);
                println!("  微基准: {per:.1} ns/次 ({iters} 次)");
            }
            libc::mprotect(page, 4096, libc::PROT_READ | libc::PROT_WRITE);
        }
        if case_failed {
            failures += 1;
            println!("  用例失败,翻译产物:");            let len = translated_len;
            let mut off = 0usize;
            while off < len {
                let w = u32::from_le_bytes(stage.0[off..off + 4].try_into().unwrap());
                let mut insn: *mut gum::cs_insn = ptr::null_mut();
                let n = unsafe {
                    cs::cs_disasm(handle, stage.0[off..].as_ptr(), len - off, off as u64, 1, &mut insn)
                };
                if n == 1 && !insn.is_null() {
                    let (size, line) = unsafe {
                        let oi = &*insn;
                        let mnemonic =
                            core::ffi::CStr::from_ptr(oi.mnemonic.as_ptr()).to_string_lossy();
                        let ops = core::ffi::CStr::from_ptr(oi.op_str.as_ptr()).to_string_lossy();
                        let line = format!("    {off:04x}: {w:#010x}  {mnemonic} {ops}");
                        let size = oi.size as usize;
                        cs::cs_free(insn, 1);
                        (size, line)
                    };
                    println!("{line}");
                    off += size.max(4);
                } else {
                    println!("    {off:04x}: {w:#010x}  (数据)");
                    off += 4;
                }
            }
        } else {
            println!("  用例通过");
        }
    }
    unsafe {
        cs::cs_close(&mut handle);
        libc::munmap(page, 4096);
    }
    if failures == 0 {
        println!("执行级验证全部通过");
    }
    failures
}
