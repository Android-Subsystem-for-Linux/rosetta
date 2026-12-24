//! Windows / Wine ARM64EC 与 WoW64 的 POD 布局、常量与上下文换算。
//!
//! 全部关键偏移与尺寸均由编译期 `offset_of!` / `size_of!` 静态断言锁死，防止与 Wine 10/11 漂移。

use asl_abi_shim::{
    EXECUTION_SEG_CS, EXECUTION_SEG_DS, EXECUTION_SEG_ES, EXECUTION_SEG_FS, EXECUTION_SEG_GS,
    EXECUTION_SEG_SS, ExecutionFloatingPoint, ExecutionRegisters, ExecutionSegments,
    ExecutionStateView,
};
use core::{
    ffi::c_void,
    mem::{offset_of, size_of},
    ptr,
    sync::atomic::AtomicU8,
};

// NTSTATUS 常量
pub const STATUS_SUCCESS: i32 = 0;
pub const STATUS_EMULATION_SYSCALL: i32 = 0x4000_0039u32 as i32;
pub const STATUS_BREAKPOINT: i32 = 0x8000_0003u32 as i32;
pub const STATUS_ACCESS_VIOLATION: i32 = 0xC000_0005u32 as i32;
pub const STATUS_ILLEGAL_INSTRUCTION: i32 = 0xC000_001Du32 as i32;
pub const STATUS_FLOAT_DENORMAL_OPERAND: i32 = 0xC000_008Du32 as i32;
pub const STATUS_FLOAT_DIVIDE_BY_ZERO: i32 = 0xC000_008Eu32 as i32;
pub const STATUS_FLOAT_INEXACT_RESULT: i32 = 0xC000_008Fu32 as i32;
pub const STATUS_FLOAT_INVALID_OPERATION: i32 = 0xC000_0090u32 as i32;
pub const STATUS_FLOAT_OVERFLOW: i32 = 0xC000_0091u32 as i32;
pub const STATUS_FLOAT_STACK_CHECK: i32 = 0xC000_0092u32 as i32;
pub const STATUS_FLOAT_UNDERFLOW: i32 = 0xC000_0093u32 as i32;
pub const STATUS_INTEGER_DIVIDE_BY_ZERO: i32 = 0xC000_0094u32 as i32;
pub const STATUS_NO_MEMORY: i32 = 0xC000_0017u32 as i32;
pub const STATUS_UNSUCCESSFUL: i32 = 0xC000_0001u32 as i32;
pub const STATUS_STACK_BUFFER_OVERRUN: i32 = 0xC000_0409u32 as i32;
pub const STATUS_ASSERTION_FAILURE: i32 = 0xC000_0420u32 as i32;

// 伪句柄与虚拟内存/线程信息常量
pub const CURRENT_PROCESS: isize = -1;
pub const CURRENT_THREAD: isize = -2;
pub const MEM_COMMIT: u32 = 0x0000_1000;
pub const MEM_RESERVE: u32 = 0x0000_2000;
pub const MEM_RELEASE: u32 = 0x0000_8000;
pub const PAGE_READWRITE: u32 = 0x04;
pub const PAGE_EXECUTE: u32 = 0x10;
pub const PAGE_EXECUTE_READ: u32 = 0x20;
pub const PAGE_EXECUTE_READWRITE: u32 = 0x40;
pub const PAGE_EXECUTE_WRITECOPY: u32 = 0x80;
pub const PAGE_EXECUTE_MASK: u32 =
    PAGE_EXECUTE | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY;
pub const THREAD_WOW64_CONTEXT: u32 = 29;

// TEB / PEB 偏移（64 位 Windows / Wine 稳定 ABI）
pub const TEB_PEB_OFFSET: usize = 0x060;
pub const TEB_TLS_SLOTS_OFFSET: usize = 0x1480;
pub const TEB_CHPE_V2_OFFSET: usize = 0x1788;
pub const TEB_WOW_TEB_OFFSET: usize = 0x180c;
pub const PEB_EC_CODE_BITMAP_OFFSET: usize = 0x368;

// WoW64 TLS 槽位（对齐 Wine winternl.h 与 wowbox64.c）
pub const WOW64_TLS_CPURESERVED: usize = 1;
pub const WOW64_TLS_MAX_NUMBER: usize = 19;
pub const WOW64_TLS_ENTRY_CONTEXT: usize = WOW64_TLS_MAX_NUMBER - 1;
pub const WOW64_TLS_EMU: usize = WOW64_TLS_MAX_NUMBER - 2;
pub const WOW64_CPURESERVED_FLAG_RESET_STATE: u16 = 0x0001;

// CONTEXT 标志位
pub const CONTEXT_AMD64: u32 = 0x0010_0000;
pub const CONTEXT_AMD64_CONTROL: u32 = CONTEXT_AMD64 | 0x0001;
pub const CONTEXT_AMD64_INTEGER: u32 = CONTEXT_AMD64 | 0x0002;
pub const CONTEXT_AMD64_SEGMENTS: u32 = CONTEXT_AMD64 | 0x0004;
pub const CONTEXT_AMD64_FLOATING_POINT: u32 = CONTEXT_AMD64 | 0x0008;
pub const CONTEXT_AMD64_FULL: u32 =
    CONTEXT_AMD64_CONTROL | CONTEXT_AMD64_INTEGER | CONTEXT_AMD64_FLOATING_POINT;
pub const CONTEXT_AMD64_XSTATE: u32 = CONTEXT_AMD64 | 0x0040;

pub const CONTEXT_ARM64: u32 = 0x0040_0000;
pub const CONTEXT_ARM64_CONTROL: u32 = CONTEXT_ARM64 | 0x0001;
pub const CONTEXT_ARM64_INTEGER: u32 = CONTEXT_ARM64 | 0x0002;
pub const CONTEXT_ARM64_FLOATING_POINT: u32 = CONTEXT_ARM64 | 0x0004;
pub const CONTEXT_ARM64_FULL: u32 =
    CONTEXT_ARM64_CONTROL | CONTEXT_ARM64_INTEGER | CONTEXT_ARM64_FLOATING_POINT;

pub const CONTEXT_I386: u32 = 0x0001_0000;
pub const CONTEXT_I386_CONTROL: u32 = CONTEXT_I386 | 0x0001;
pub const CONTEXT_I386_INTEGER: u32 = CONTEXT_I386 | 0x0002;
pub const CONTEXT_I386_SEGMENTS: u32 = CONTEXT_I386 | 0x0004;
pub const CONTEXT_I386_FLOATING_POINT: u32 = CONTEXT_I386 | 0x0008;
pub const CONTEXT_I386_DEBUG_REGISTERS: u32 = CONTEXT_I386 | 0x0010;
pub const CONTEXT_I386_EXTENDED_REGISTERS: u32 = CONTEXT_I386 | 0x0020;
pub const CONTEXT_I386_FULL: u32 =
    CONTEXT_I386_CONTROL | CONTEXT_I386_INTEGER | CONTEXT_I386_SEGMENTS;

pub const XSTATE_MASK_AVX: u64 = 1 << 2;

// 默认 Windows 段选择子
pub const DEFAULT_X64_SELECTORS: [u16; 6] = [0x2b, 0x33, 0x2b, 0x2b, 0x53, 0x2b];
pub const DEFAULT_X86_SELECTORS: [u16; 6] = [0x2b, 0x23, 0x2b, 0x2b, 0x53, 0x2b];

// Linux FPE_* si_code（与 shim ExecutionExit::FloatingPoint detail 契约一致）
const LINUX_FPE_INTDIV: u64 = 1;
const LINUX_FPE_FLTDIV: u64 = 3;
const LINUX_FPE_FLTOVF: u64 = 4;
const LINUX_FPE_FLTUND: u64 = 5;
const LINUX_FPE_FLTRES: u64 = 6;
const LINUX_FPE_FLTINV: u64 = 7;
const LINUX_FPE_FLTSUB: u64 = 8;

#[repr(C)]
pub struct ChpeV2CpuAreaInfo {
    pub in_simulation: AtomicU8,
    pub in_syscall_callback: u8,
    pub _pad: [u8; 6],
    pub emulator_stack_base: u64,
    pub emulator_stack_limit: u64,
    pub context_amd64: *mut ContextAmd64,
    pub suspend_doorbell: *mut u32,
    pub loading_module_modflag: u64,
    pub emulator_data: [*mut c_void; 4],
    pub emulator_data_inline: u64,
}

#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct XmmSaveArea32 {
    pub control_word: u16,
    pub status_word: u16,
    pub tag_word: u8,
    pub reserved1: u8,
    pub error_opcode: u16,
    pub error_offset: u32,
    pub error_selector: u16,
    pub reserved2: u16,
    pub data_offset: u32,
    pub data_selector: u16,
    pub reserved3: u16,
    pub mx_csr: u32,
    pub mx_csr_mask: u32,
    pub float_registers: [[u8; 16]; 8],
    pub xmm_registers: [[u8; 16]; 16],
    pub reserved4: [u8; 96],
}

impl Default for XmmSaveArea32 {
    fn default() -> Self {
        Self {
            control_word: 0x037f,
            status_word: 0,
            tag_word: 0,
            reserved1: 0,
            error_opcode: 0,
            error_offset: 0,
            error_selector: 0,
            reserved2: 0,
            data_offset: 0,
            data_selector: 0,
            reserved3: 0,
            mx_csr: 0x1f80,
            mx_csr_mask: 0xffff,
            float_registers: [[0; 16]; 8],
            xmm_registers: [[0; 16]; 16],
            reserved4: [0; 96],
        }
    }
}

/// AMD64 / ARM64EC `CONTEXT`（1232 B / `0x4d0`）。
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct ContextAmd64 {
    pub home: [u64; 6],
    pub context_flags: u32,
    pub mx_csr: u32,
    pub seg_cs: u16,
    pub seg_ds: u16,
    pub seg_es: u16,
    pub seg_fs: u16,
    pub seg_gs: u16,
    pub seg_ss: u16,
    pub eflags: u32,
    pub dr: [u64; 6],
    /// 按 x86 顺序排列：RAX, RCX, RDX, RBX, RSP, RBP, RSI, RDI, R8..R15。
    pub gpr: [u64; 16],
    pub rip: u64,
    pub flt_save: XmmSaveArea32,
    pub vector_register: [[u8; 16]; 26],
    pub vector_control: u64,
    pub debug_control: u64,
    pub last_branch_to_rip: u64,
    pub last_branch_from_rip: u64,
    pub last_exception_to_rip: u64,
    pub last_exception_from_rip: u64,
}

impl Default for ContextAmd64 {
    fn default() -> Self {
        Self {
            home: [0; 6],
            context_flags: 0,
            mx_csr: 0x1f80,
            seg_cs: 0x33,
            seg_ds: 0x2b,
            seg_es: 0x2b,
            seg_fs: 0x53,
            seg_gs: 0x2b,
            seg_ss: 0x2b,
            eflags: 2,
            dr: [0; 6],
            gpr: [0; 16],
            rip: 0,
            flt_save: XmmSaveArea32::default(),
            vector_register: [[0; 16]; 26],
            vector_control: 0,
            debug_control: 0,
            last_branch_to_rip: 0,
            last_branch_from_rip: 0,
            last_exception_to_rip: 0,
            last_exception_from_rip: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ContextChunk {
    pub offset: i32,
    pub length: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ContextEx {
    pub all: ContextChunk,
    pub legacy: ContextChunk,
    pub xstate: ContextChunk,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct XStateArea {
    pub mask: u64,
    pub compaction_mask: u64,
    pub reserved: [u64; 6],
    pub ymm_high: [[u8; 16]; 16],
}

/// ARM64 `ARM64_NT_CONTEXT`（912 B / `0x390`）。
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct Arm64NtContext {
    pub context_flags: u32,
    pub cpsr: u32,
    pub x: [u64; 29],
    pub fp: u64,
    pub lr: u64,
    pub sp: u64,
    pub pc: u64,
    pub v: [[u8; 16]; 32],
    pub fpcr: u32,
    pub fpsr: u32,
    pub bcr: [u32; 8],
    pub bvr: [u64; 8],
    pub wcr: [u32; 2],
    pub wvr: [u64; 2],
}

impl Default for Arm64NtContext {
    fn default() -> Self {
        Self {
            context_flags: 0,
            cpsr: 0,
            x: [0; 29],
            fp: 0,
            lr: 0,
            sp: 0,
            pc: 0,
            v: [[0; 16]; 32],
            fpcr: 0,
            fpsr: 0,
            bcr: [0; 8],
            bvr: [0; 8],
            wcr: [0; 2],
            wvr: [0; 2],
        }
    }
}

/// 64 位 `EXCEPTION_RECORD`（152 B / `0x98`）。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ExceptionRecord {
    pub exception_code: i32,
    pub exception_flags: u32,
    pub exception_record: *mut ExceptionRecord,
    pub exception_address: *mut c_void,
    pub number_parameters: u32,
    pub _pad: u32,
    pub exception_information: [u64; 15],
}

impl Default for ExceptionRecord {
    fn default() -> Self {
        Self {
            exception_code: 0,
            exception_flags: 0,
            exception_record: ptr::null_mut(),
            exception_address: ptr::null_mut(),
            number_parameters: 0,
            _pad: 0,
            exception_information: [0; 15],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ExceptionPointers {
    pub exception_record: *mut ExceptionRecord,
    pub context_record: *mut c_void,
}

/// Wine `signal_arm64ec.c` `KiUserExceptionDispatcher` 栈帧布局：
/// `[sp + 0x000]` 为 `ARM64_NT_CONTEXT`（零填充至 `0x3b0`），`[sp + 0x3b0]` 为 `EXCEPTION_RECORD`。
#[repr(C, align(16))]
pub struct KiExceptionFrame {
    pub context: Arm64NtContext,
    pub context_ex_pad: [u8; 0x20],
    pub record: ExceptionRecord,
    pub _align_pad: [u8; 8],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Wow64FloatingSaveArea {
    pub control_word: u32,
    pub status_word: u32,
    pub tag_word: u32,
    pub error_offset: u32,
    pub error_selector: u32,
    pub data_offset: u32,
    pub data_selector: u32,
    pub register_area: [u8; 80],
    pub cr0_npx_state: u32,
}

impl Default for Wow64FloatingSaveArea {
    fn default() -> Self {
        Self {
            control_word: 0x037f,
            status_word: 0,
            tag_word: 0xffff,
            error_offset: 0,
            error_selector: 0,
            data_offset: 0,
            data_selector: 0,
            register_area: [0; 80],
            cr0_npx_state: 0,
        }
    }
}

/// 32 位 `WOW64_CONTEXT`（716 B / `0x2cc`）。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Wow64Context {
    pub context_flags: u32,
    pub dr: [u32; 6],
    pub float_save: Wow64FloatingSaveArea,
    pub seg_gs: u32,
    pub seg_fs: u32,
    pub seg_es: u32,
    pub seg_ds: u32,
    pub edi: u32,
    pub esi: u32,
    pub ebx: u32,
    pub edx: u32,
    pub ecx: u32,
    pub eax: u32,
    pub ebp: u32,
    pub eip: u32,
    pub seg_cs: u32,
    pub eflags: u32,
    pub esp: u32,
    pub seg_ss: u32,
    pub extended_registers: [u8; 512],
}

impl Default for Wow64Context {
    fn default() -> Self {
        Self {
            context_flags: 0,
            dr: [0; 6],
            float_save: Wow64FloatingSaveArea::default(),
            seg_gs: 0x2b,
            seg_fs: 0x53,
            seg_es: 0x2b,
            seg_ds: 0x2b,
            edi: 0,
            esi: 0,
            ebx: 0,
            edx: 0,
            ecx: 0,
            eax: 0,
            ebp: 0,
            eip: 0,
            seg_cs: 0x23,
            eflags: 2,
            esp: 0,
            seg_ss: 0x2b,
            extended_registers: [0; 512],
        }
    }
}

#[repr(C)]
pub struct Wow64CpuReserved {
    pub flags: u16,
    pub machine: u16,
}

#[repr(C)]
pub struct SystemCpuInformation {
    pub processor_architecture: u16,
    pub processor_level: u16,
    pub processor_revision: u16,
    pub maximum_processors: u16,
    pub processor_feature_bits: u32,
}

/// `asl.xtajit64.dll` 线程私有状态，指针存于 `ChpeV2CpuAreaInfo.emulator_data[0]`。
/// `view` 位于偏移 0，使 `ThreadState*` 即为 `EXECUTION_ENTER_PACKED` 的 `x22 (view_addr)`。
#[repr(C, align(16))]
pub struct Arm64EcThreadState {
    pub view: ExecutionStateView,
    pub _pad: u64,
    pub registers: ExecutionRegisters,
    pub segments: ExecutionSegments,
    pub floating_point: ExecutionFloatingPoint,
}

impl Arm64EcThreadState {
    /// 绑定内部视图指针与默认段/浮点状态。
    pub fn init(&mut self, teb: u64, doorbell: u64) {
        self.registers = ExecutionRegisters::default();
        self.segments = ExecutionSegments {
            fs: 0,
            gs: teb,
            selectors: DEFAULT_X64_SELECTORS,
            reserved: 0,
        };
        self.floating_point = ExecutionFloatingPoint::default();
        self.view = ExecutionStateView {
            registers: ptr::addr_of_mut!(self.registers) as u64,
            segments: ptr::addr_of_mut!(self.segments) as u64,
            floating_point: ptr::addr_of_mut!(self.floating_point) as u64,
            flags: 0,
            doorbell,
        };
    }
}

/// `asl.xtajit.dll` 线程私有状态，指针存于 `TEB->TlsSlots[WOW64_TLS_EMU]`。
#[repr(C, align(16))]
pub struct Wow64ThreadState {
    pub view: ExecutionStateView,
    pub in_simulation: AtomicU8,
    pub _pad: [u8; 23],
    pub registers: ExecutionRegisters,
    pub segments: ExecutionSegments,
    pub floating_point: ExecutionFloatingPoint,
}

impl Wow64ThreadState {
    pub fn init(&mut self, flags: u64) {
        self.in_simulation = AtomicU8::new(0);
        self.registers = ExecutionRegisters::default();
        self.segments = ExecutionSegments {
            fs: 0,
            gs: 0,
            selectors: DEFAULT_X86_SELECTORS,
            reserved: 0,
        };
        self.floating_point = ExecutionFloatingPoint::default();
        self.view = ExecutionStateView {
            registers: ptr::addr_of_mut!(self.registers) as u64,
            segments: ptr::addr_of_mut!(self.segments) as u64,
            floating_point: ptr::addr_of_mut!(self.floating_point) as u64,
            flags,
            doorbell: 0,
        };
    }
}

// ============================================================================
// 编译期布局静态断言（防 ABI 漂移）
// ============================================================================
const _: () = {
    assert!(offset_of!(ChpeV2CpuAreaInfo, in_simulation) == 0x00);
    assert!(offset_of!(ChpeV2CpuAreaInfo, in_syscall_callback) == 0x01);
    assert!(offset_of!(ChpeV2CpuAreaInfo, emulator_stack_base) == 0x08);
    assert!(offset_of!(ChpeV2CpuAreaInfo, emulator_stack_limit) == 0x10);
    assert!(offset_of!(ChpeV2CpuAreaInfo, context_amd64) == 0x18);
    assert!(offset_of!(ChpeV2CpuAreaInfo, suspend_doorbell) == 0x20);
    assert!(offset_of!(ChpeV2CpuAreaInfo, loading_module_modflag) == 0x28);
    assert!(offset_of!(ChpeV2CpuAreaInfo, emulator_data) == 0x30);
    assert!(offset_of!(ChpeV2CpuAreaInfo, emulator_data_inline) == 0x50);
    assert!(size_of::<ChpeV2CpuAreaInfo>() == 0x58);

    assert!(size_of::<XmmSaveArea32>() == 512);
    assert!(offset_of!(XmmSaveArea32, mx_csr) == 0x18);
    assert!(offset_of!(XmmSaveArea32, float_registers) == 0x20);
    assert!(offset_of!(XmmSaveArea32, xmm_registers) == 0xa0);

    assert!(size_of::<ContextAmd64>() == 0x4d0);
    assert!(offset_of!(ContextAmd64, context_flags) == 0x030);
    assert!(offset_of!(ContextAmd64, mx_csr) == 0x034);
    assert!(offset_of!(ContextAmd64, eflags) == 0x044);
    assert!(offset_of!(ContextAmd64, gpr) == 0x078);
    assert!(offset_of!(ContextAmd64, rip) == 0x0f8);
    assert!(offset_of!(ContextAmd64, flt_save) == 0x100);

    assert!(size_of::<ContextEx>() == 24);
    assert!(offset_of!(XStateArea, ymm_high) == 0x40);

    assert!(size_of::<Arm64NtContext>() == 0x390);
    assert!(offset_of!(Arm64NtContext, cpsr) == 0x004);
    assert!(offset_of!(Arm64NtContext, x) == 0x008);
    assert!(offset_of!(Arm64NtContext, fp) == 0x0f0);
    assert!(offset_of!(Arm64NtContext, lr) == 0x0f8);
    assert!(offset_of!(Arm64NtContext, sp) == 0x100);
    assert!(offset_of!(Arm64NtContext, pc) == 0x108);
    assert!(offset_of!(Arm64NtContext, v) == 0x110);
    assert!(offset_of!(Arm64NtContext, fpcr) == 0x310);

    assert!(size_of::<ExceptionRecord>() == 0x98);
    assert!(offset_of!(ExceptionRecord, exception_address) == 0x10);
    assert!(offset_of!(ExceptionRecord, exception_information) == 0x20);
    assert!(offset_of!(KiExceptionFrame, record) == 0x3b0);
    assert!(size_of::<KiExceptionFrame>().is_multiple_of(16));

    assert!(size_of::<Wow64FloatingSaveArea>() == 0x70);
    assert!(size_of::<Wow64Context>() == 0x2cc);
    assert!(offset_of!(Wow64Context, float_save) == 0x01c);
    assert!(offset_of!(Wow64Context, seg_gs) == 0x08c);
    assert!(offset_of!(Wow64Context, edi) == 0x09c);
    assert!(offset_of!(Wow64Context, ebp) == 0x0b4);
    assert!(offset_of!(Wow64Context, extended_registers) == 0x0cc);
    assert!(size_of::<Wow64CpuReserved>() == 4);
    assert!(size_of::<SystemCpuInformation>() == 12);

    assert!(offset_of!(Arm64EcThreadState, view) == 0x000);
    assert!(offset_of!(Arm64EcThreadState, registers) == 0x030);
    assert!(offset_of!(Arm64EcThreadState, segments) == 0x2c0);
    assert!(offset_of!(Arm64EcThreadState, floating_point) == 0x2e0);
    assert!(size_of::<Arm64EcThreadState>() == 0x380);
};

// ============================================================================
// 标志位、浮点、上下文与 CPU 特性换算
// ============================================================================

/// x64 `RFLAGS`（CF=0, ZF=6, SF=7, OF=11）-> ARM64 `CPSR/NZCV`（N=31, Z=30, C=29, V=28）。
#[inline]
pub const fn rflags_to_nzcv(rflags: u64) -> u32 {
    let cf = (rflags & 1) as u32;
    let zf = ((rflags >> 6) & 1) as u32;
    let sf = ((rflags >> 7) & 1) as u32;
    let of = ((rflags >> 11) & 1) as u32;
    (sf << 31) | (zf << 30) | (cf << 29) | (of << 28)
}

/// ARM64 `CPSR/NZCV` -> x64 `RFLAGS`（保留位 bit 1 = 1，清 `DF = 0`）。
#[inline]
pub const fn nzcv_to_rflags(nzcv: u32) -> u64 {
    let cf = ((nzcv >> 29) & 1) as u64;
    let zf = ((nzcv >> 30) & 1) as u64;
    let sf = ((nzcv >> 31) & 1) as u64;
    let of = ((nzcv >> 28) & 1) as u64;
    0x2 | cf | (zf << 6) | (sf << 7) | (of << 11)
}

/// `FXSAVE` 8 位缩写 FTW（1=非空, 0=空）-> 物理 16 位 FTW（`0b11`=空, `0b00`=有效）。
#[inline]
pub const fn abridged_to_full_ftw(abridged: u8) -> u16 {
    let mut full = 0u16;
    let mut i = 0u32;
    while i < 8 {
        if ((abridged >> i) & 1) == 0 {
            full |= 0b11u16 << (i * 2);
        }
        i += 1;
    }
    full
}

/// 物理 16 位 FTW -> `FXSAVE` 8 位缩写 FTW。
#[inline]
pub const fn full_to_abridged_ftw(full: u16) -> u8 {
    let mut abridged = 0u8;
    let mut i = 0u32;
    while i < 8 {
        if ((full >> (i * 2)) & 0b11) != 0b11 {
            abridged |= 1u8 << i;
        }
        i += 1;
    }
    abridged
}

pub fn fp_to_xmm_save(
    regs: &ExecutionRegisters,
    fp: &ExecutionFloatingPoint,
    xmm_count: usize,
    out: &mut XmmSaveArea32,
) {
    let fcw = fp.status as u16;
    let fsw = (fp.status >> 16) as u16;
    let ftw = (fp.status >> 32) as u16;
    let fop = (fp.status >> 48) as u16;
    let top = ((fsw >> 11) & 7) as usize;
    out.control_word = fcw;
    out.status_word = fsw;
    out.tag_word = full_to_abridged_ftw(ftw);
    out.error_opcode = fop;
    out.error_offset = fp.ip as u32;
    out.error_selector = fp.selectors as u16;
    out.data_offset = fp.dp as u32;
    out.data_selector = (fp.selectors >> 16) as u16;
    out.mx_csr = fp.mxcsr;
    out.mx_csr_mask = 0xffff;
    for k in 0..8 {
        out.float_registers[k] = fp.values[(top + k) & 7];
    }
    out.xmm_registers[..xmm_count].copy_from_slice(&regs.vectors[..xmm_count]);
}

pub fn xmm_save_to_fp(
    src: &XmmSaveArea32,
    xmm_count: usize,
    regs: &mut ExecutionRegisters,
    fp: &mut ExecutionFloatingPoint,
) {
    let top = ((src.status_word >> 11) & 7) as usize;
    let full_ftw = abridged_to_full_ftw(src.tag_word);
    fp.status = u64::from(src.control_word)
        | (u64::from(src.status_word) << 16)
        | (u64::from(full_ftw) << 32)
        | (u64::from(src.error_opcode) << 48);
    fp.selectors = u32::from(src.error_selector) | (u32::from(src.data_selector) << 16);
    fp.mxcsr = src.mx_csr;
    fp.ip = u64::from(src.error_offset);
    fp.dp = u64::from(src.data_offset);
    for k in 0..8 {
        fp.values[(top + k) & 7] = src.float_registers[k];
    }
    regs.vectors[..xmm_count].copy_from_slice(&src.xmm_registers[..xmm_count]);
}

pub fn state_to_context_amd64(state: &Arm64EcThreadState, ctx: &mut ContextAmd64) {
    ctx.context_flags |= CONTEXT_AMD64_FULL | CONTEXT_AMD64_SEGMENTS;
    ctx.gpr = state.registers.gpr;
    ctx.rip = state.registers.pc;
    ctx.eflags = (state.registers.flags as u32) | 2;
    ctx.mx_csr = state.floating_point.mxcsr;
    ctx.seg_es = state.segments.selectors[EXECUTION_SEG_ES as usize];
    ctx.seg_cs = state.segments.selectors[EXECUTION_SEG_CS as usize];
    ctx.seg_ss = state.segments.selectors[EXECUTION_SEG_SS as usize];
    ctx.seg_ds = state.segments.selectors[EXECUTION_SEG_DS as usize];
    ctx.seg_fs = state.segments.selectors[EXECUTION_SEG_FS as usize];
    ctx.seg_gs = state.segments.selectors[EXECUTION_SEG_GS as usize];
    fp_to_xmm_save(
        &state.registers,
        &state.floating_point,
        16,
        &mut ctx.flt_save,
    );
}

pub fn context_amd64_to_state(ctx: &ContextAmd64, state: &mut Arm64EcThreadState) {
    state.registers.gpr = ctx.gpr;
    state.registers.pc = ctx.rip;
    state.registers.flags = u64::from(ctx.eflags | 2);
    state.segments.selectors = [
        ctx.seg_es, ctx.seg_cs, ctx.seg_ss, ctx.seg_ds, ctx.seg_fs, ctx.seg_gs,
    ];
    xmm_save_to_fp(
        &ctx.flt_save,
        16,
        &mut state.registers,
        &mut state.floating_point,
    );
    state.floating_point.mxcsr = ctx.mx_csr;
}

/// 若 `ctx` 紧随合法 `CONTEXT_EX` + `XSTATE` 区域，将 YMM 高 128 位导出至其中。
///
/// # Safety
///
/// 调用方须保证当 `ctx.context_flags & CONTEXT_AMD64_XSTATE != 0` 时，`ctx` 之后存在
/// Wine/Windows 分配的合法 `CONTEXT_EX` 与其指向的 `XStateArea`。
pub unsafe fn export_amd64_xstate(state: &Arm64EcThreadState, ctx: *mut ContextAmd64) {
    // SAFETY: 仅在调用方已声明 `CONTEXT_AMD64_XSTATE` 且长度覆盖 `XStateArea` 时写入。
    unsafe {
        if ((*ctx).context_flags & CONTEXT_AMD64_XSTATE) == 0 {
            return;
        }
        let ex = ctx.add(1).cast::<ContextEx>();
        if ((*ex).xstate.length as usize) < size_of::<XStateArea>() {
            return;
        }
        let xstate = (ex.cast::<u8>())
            .offset((*ex).xstate.offset as isize)
            .cast::<XStateArea>();
        (*xstate).mask |= XSTATE_MASK_AVX;
        (*xstate).ymm_high = *state.registers.vectors[16..32].as_ptr().cast();
    }
}

/// 将 `Arm64EcThreadState` 映射回 ARM64EC 寄存器布局的 `ARM64_NT_CONTEXT`。
pub fn state_to_arm64_context(state: &Arm64EcThreadState, teb: u64, out: &mut Arm64NtContext) {
    let g = &state.registers.gpr;
    out.context_flags = CONTEXT_ARM64_FULL;
    out.cpsr = rflags_to_nzcv(state.registers.flags);
    out.x[0] = g[1]; // RCX
    out.x[1] = g[2]; // RDX
    out.x[2] = g[8]; // R8
    out.x[3] = g[9]; // R9
    out.x[4] = g[10]; // R10
    out.x[5] = g[11]; // R11
    out.x[8] = g[0]; // RAX
    out.x[18] = teb;
    out.x[19] = g[12]; // R12
    out.x[20] = g[13]; // R13
    out.x[21] = g[14]; // R14
    out.x[22] = g[15]; // R15
    out.x[25] = g[6]; // RSI
    out.x[26] = g[7]; // RDI
    out.x[27] = g[3]; // RBX
    out.fp = g[5]; // RBP
    out.sp = g[4]; // RSP
    out.pc = state.registers.pc;
    out.v[..16].copy_from_slice(&state.registers.vectors[..16]);
}

pub fn state_to_wow64_context(state: &Wow64ThreadState, ctx: &mut Wow64Context) {
    let g = &state.registers.gpr;
    ctx.eax = g[0] as u32;
    ctx.ecx = g[1] as u32;
    ctx.edx = g[2] as u32;
    ctx.ebx = g[3] as u32;
    ctx.esp = g[4] as u32;
    ctx.ebp = g[5] as u32;
    ctx.esi = g[6] as u32;
    ctx.edi = g[7] as u32;
    ctx.eip = state.registers.pc as u32;
    ctx.eflags = (state.registers.flags as u32) | 2;
    ctx.seg_es = u32::from(state.segments.selectors[EXECUTION_SEG_ES as usize]);
    ctx.seg_cs = u32::from(state.segments.selectors[EXECUTION_SEG_CS as usize]);
    ctx.seg_ss = u32::from(state.segments.selectors[EXECUTION_SEG_SS as usize]);
    ctx.seg_ds = u32::from(state.segments.selectors[EXECUTION_SEG_DS as usize]);
    ctx.seg_fs = u32::from(state.segments.selectors[EXECUTION_SEG_FS as usize]);
    ctx.seg_gs = u32::from(state.segments.selectors[EXECUTION_SEG_GS as usize]);

    let fp = &state.floating_point;
    let fcw = fp.status as u16;
    let fsw = (fp.status >> 16) as u16;
    let ftw = (fp.status >> 32) as u16;
    let top = ((fsw >> 11) & 7) as usize;
    ctx.float_save.control_word = u32::from(fcw);
    ctx.float_save.status_word = u32::from(fsw);
    ctx.float_save.tag_word = u32::from(ftw);
    ctx.float_save.error_offset = fp.ip as u32;
    ctx.float_save.error_selector = u32::from(fp.selectors as u16);
    ctx.float_save.data_offset = fp.dp as u32;
    ctx.float_save.data_selector = u32::from((fp.selectors >> 16) as u16);
    for k in 0..8 {
        ctx.float_save.register_area[k * 10..k * 10 + 10]
            .copy_from_slice(&fp.values[(top + k) & 7][..10]);
    }
    let mut fx = XmmSaveArea32::default();
    fp_to_xmm_save(&state.registers, fp, 8, &mut fx);
    // SAFETY: `XmmSaveArea32` 为 512 字节 POD，与 `extended_registers` 尺寸一致。
    unsafe {
        ptr::copy_nonoverlapping(
            ptr::addr_of!(fx).cast::<u8>(),
            ctx.extended_registers.as_mut_ptr(),
            size_of::<XmmSaveArea32>(),
        );
    }
}

pub fn wow64_context_to_state(ctx: &Wow64Context, state: &mut Wow64ThreadState) {
    state.registers.gpr[0] = u64::from(ctx.eax);
    state.registers.gpr[1] = u64::from(ctx.ecx);
    state.registers.gpr[2] = u64::from(ctx.edx);
    state.registers.gpr[3] = u64::from(ctx.ebx);
    state.registers.gpr[4] = u64::from(ctx.esp);
    state.registers.gpr[5] = u64::from(ctx.ebp);
    state.registers.gpr[6] = u64::from(ctx.esi);
    state.registers.gpr[7] = u64::from(ctx.edi);
    state.registers.pc = u64::from(ctx.eip);
    state.registers.flags = u64::from(ctx.eflags | 2);
    state.segments.selectors = [
        ctx.seg_es as u16,
        ctx.seg_cs as u16,
        ctx.seg_ss as u16,
        ctx.seg_ds as u16,
        ctx.seg_fs as u16,
        ctx.seg_gs as u16,
    ];
    wow64_fpu_to_state(ctx, state);
}

pub fn wow64_fpu_to_state(ctx: &Wow64Context, state: &mut Wow64ThreadState) {
    let mut fx = XmmSaveArea32::default();
    // SAFETY: `extended_registers` 为 512 字节字节数组，`XmmSaveArea32` 为同尺寸 POD。
    unsafe {
        ptr::copy_nonoverlapping(
            ctx.extended_registers.as_ptr(),
            ptr::addr_of_mut!(fx).cast::<u8>(),
            size_of::<XmmSaveArea32>(),
        );
    }
    xmm_save_to_fp(&fx, 8, &mut state.registers, &mut state.floating_point);
    // 同步 32 位 `FloatSave` 80 位寄存器与完整 16 位 FTW（若已由调用方更新）。
    let fsw = ctx.float_save.status_word as u16;
    let top = ((fsw >> 11) & 7) as usize;
    let fcw = ctx.float_save.control_word as u16;
    let ftw = ctx.float_save.tag_word as u16;
    state.floating_point.status = u64::from(fcw)
        | (u64::from(fsw) << 16)
        | (u64::from(ftw) << 32)
        | (u64::from(fx.error_opcode) << 48);
    for k in 0..8 {
        let slot = &mut state.floating_point.values[(top + k) & 7];
        slot[..10].copy_from_slice(&ctx.float_save.register_area[k * 10..k * 10 + 10]);
        slot[10..16].fill(0);
    }
}

pub fn copy_wow64_context_masked(dst: &mut Wow64Context, src: &Wow64Context, flags: u32) {
    if (flags & CONTEXT_I386_CONTROL & !CONTEXT_I386) != 0 {
        dst.ebp = src.ebp;
        dst.eip = src.eip;
        dst.seg_cs = src.seg_cs;
        dst.eflags = src.eflags;
        dst.esp = src.esp;
        dst.seg_ss = src.seg_ss;
    }
    if (flags & CONTEXT_I386_INTEGER & !CONTEXT_I386) != 0 {
        dst.edi = src.edi;
        dst.esi = src.esi;
        dst.ebx = src.ebx;
        dst.edx = src.edx;
        dst.ecx = src.ecx;
        dst.eax = src.eax;
    }
    if (flags & CONTEXT_I386_SEGMENTS & !CONTEXT_I386) != 0 {
        dst.seg_gs = src.seg_gs;
        dst.seg_fs = src.seg_fs;
        dst.seg_es = src.seg_es;
        dst.seg_ds = src.seg_ds;
    }
    if (flags & CONTEXT_I386_FLOATING_POINT & !CONTEXT_I386) != 0 {
        dst.float_save = src.float_save;
    }
    if (flags & CONTEXT_I386_DEBUG_REGISTERS & !CONTEXT_I386) != 0 {
        dst.dr = src.dr;
    }
    if (flags & CONTEXT_I386_EXTENDED_REGISTERS & !CONTEXT_I386) != 0 {
        dst.extended_registers = src.extended_registers;
    }
}

/// 将 Linux `FPE_*` `si_code` 映射为 Win32 `STATUS_FLOAT_*`。
#[inline]
pub const fn linux_fpe_to_ntstatus(si_code: u64) -> i32 {
    match si_code {
        LINUX_FPE_INTDIV => STATUS_INTEGER_DIVIDE_BY_ZERO,
        LINUX_FPE_FLTDIV => STATUS_FLOAT_DIVIDE_BY_ZERO,
        LINUX_FPE_FLTOVF => STATUS_FLOAT_OVERFLOW,
        LINUX_FPE_FLTUND => STATUS_FLOAT_UNDERFLOW,
        LINUX_FPE_FLTRES => STATUS_FLOAT_INEXACT_RESULT,
        LINUX_FPE_FLTINV => STATUS_FLOAT_INVALID_OPERATION,
        LINUX_FPE_FLTSUB => STATUS_FLOAT_STACK_CHECK,
        _ => STATUS_FLOAT_DENORMAL_OPERAND,
    }
}

/// 与 `runtime/executor/rust/src/helpers/cpuid.rs` 一致的真实特性回报。
#[inline]
pub const fn is_processor_feature_present(feature: u32, is_64bit: bool) -> u8 {
    match feature {
        2 | 3 | 6 | 8 | 10 | 12 | 13 | 23 | 36 | 37 | 38 => 1,
        14 => is_64bit as u8,
        _ => 0,
    }
}

/// 按 `shim` CPUID 模型填充 `SYSTEM_CPU_INFORMATION`（保留 Wine 预填的 `maximum_processors`）。
pub fn update_processor_information(info: &mut SystemCpuInformation, is_64bit: bool) {
    // PROCESSOR_ARCHITECTURE_AMD64 = 9, PROCESSOR_ARCHITECTURE_INTEL = 0
    info.processor_architecture = if is_64bit { 9 } else { 0 };
    info.processor_level = 6;
    info.processor_revision = 0x4501;
    // 对齐 Wine winternl.h `CPU_FEATURE_*` 与 `cpuid.rs` 特性集合。
    const COMMON_BITS: u32 = 0x0000_0001 // VME
        | 0x0000_0002 // TSC
        | 0x0000_0004 // CMOV
        | 0x0000_0008 // PGE
        | 0x0000_0010 // PSE
        | 0x0000_0020 // MTRR
        | 0x0000_0040 // CX8
        | 0x0000_0080 // MMX
        | 0x0000_0100 // X86
        | 0x0000_0200 // PAT
        | 0x0000_0400 // FXSR
        | 0x0000_1000 // SSE
        | 0x0000_2000 // SSE2
        | 0x0000_8000 // PAE
        | 0x0001_0000 // NX
        | 0x0002_0000 // SSE3
        | 0x0004_0000 // SSSE3
        | 0x0008_0000 // SSE4.1
        | 0x0010_0000 // SSE4.2
        | 0x0020_0000; // POPCNT
    info.processor_feature_bits = if is_64bit {
        COMMON_BITS | 0x0000_0800 | 0x0040_0000 | 0x0080_0000 // SEP | CX128 | 64BIT
    } else {
        COMMON_BITS
    };
}
