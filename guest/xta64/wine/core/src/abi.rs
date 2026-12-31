//! Windows / Wine ARM64EC 与 WoW64 的 POD 布局、常量与编译期静态断言。

use asl_abi_shim::{
    ExecutionFloatingPoint, ExecutionRegisters, ExecutionSegments, ExecutionStateView,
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
pub const STATUS_INVALID_PARAMETER: i32 = 0xC000_000Du32 as i32;
pub const STATUS_ACCESS_DENIED: i32 = 0xC000_0022u32 as i32;
pub const STATUS_UNSUCCESSFUL: i32 = 0xC000_0001u32 as i32;
pub const STATUS_STACK_BUFFER_OVERRUN: i32 = 0xC000_0409u32 as i32;
pub const STATUS_ASSERTION_FAILURE: i32 = 0xC000_0420u32 as i32;
pub const EXCEPTION_NONCONTINUABLE: u32 = 0x0000_0001;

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
pub const PAGE_EXECUTE_READ_MASK: u32 =
    PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY;
pub const PAGE_GUARD: u32 = 0x100;
pub const THREAD_BASIC_INFORMATION_CLASS: u32 = 0;
pub const THREAD_WOW64_CONTEXT: u32 = 29;
pub const SYSTEM_BASIC_INFORMATION_CLASS: u32 = 0;

// TEB / PEB / ProcessParameters / KUSER_SHARED_DATA 偏移（64 位 Windows / Wine 11.16 稳定 ABI）
pub const TEB_PEB_OFFSET: usize = 0x060;
pub const TEB_TLS_SLOTS_OFFSET: usize = 0x1480;
pub const TEB_CHPE_V2_OFFSET: usize = 0x1788;
pub const TEB_WOW_TEB_OFFSET: usize = 0x180c;
pub const PEB_PROCESS_PARAMETERS_OFFSET: usize = 0x020;
pub const PEB_EC_CODE_BITMAP_OFFSET: usize = 0x368;
pub const PROCESS_PARAMETERS_ENVIRONMENT_OFFSET: usize = 0x080;
pub const PROCESS_PARAMETERS_ENVIRONMENT_SIZE_OFFSET: usize = 0x3f0;
pub const KUSER_SHARED_DATA_ADDR: usize = 0x7ffe_0000;
pub const KUSER_SHARED_DATA_PROCESSOR_FEATURES_OFFSET: usize = 0x274;
pub const PF_ARM_V83_LRCPC_INSTRUCTIONS_AVAILABLE: usize = 45;

// WoW64 TLS 槽位（对齐 Wine winternl.h 与 wowbox64.c）
pub const WOW64_TLS_CPURESERVED: usize = 1;
pub const WOW64_TLS_WOW64INFO: usize = 10;
pub const WOW64_TLS_MAX_NUMBER: usize = 19;
pub const WOW64_TLS_ENTRY_CONTEXT: usize = WOW64_TLS_MAX_NUMBER - 1;
pub const WOW64_TLS_EMU: usize = WOW64_TLS_MAX_NUMBER - 2;
pub const WOW64_CPURESERVED_FLAG_RESET_STATE: u16 = 0x0001;
pub const WOW64_CPUFLAGS_SOFTWARE: u32 = 0x0002;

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
pub const CONTEXT_I386_FULL_EXT: u32 = CONTEXT_I386_CONTROL
    | CONTEXT_I386_INTEGER
    | CONTEXT_I386_SEGMENTS
    | CONTEXT_I386_FLOATING_POINT
    | CONTEXT_I386_EXTENDED_REGISTERS;

pub const XSTATE_MASK_AVX: u64 = 1 << 2;
pub const DEFAULT_X64_SELECTORS: [u16; 6] = [0x2b, 0x33, 0x2b, 0x2b, 0x53, 0x2b];
pub const DEFAULT_X86_SELECTORS: [u16; 6] = [0x2b, 0x23, 0x2b, 0x2b, 0x53, 0x2b];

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
    pub _pad: u64,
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
#[derive(Clone, Copy, Default)]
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

/// Wine `signal_arm64ec.c` `KiUserExceptionDispatcher` 栈帧布局（`record` 位于 `+0x3b0`）。
#[repr(C, align(16))]
pub struct KiExceptionFrame {
    pub context: Arm64NtContext,
    pub context_ex_pad: [u8; 0x20],
    pub record: ExceptionRecord,
    pub _align_pad: [u8; 8],
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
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

/// Wine 11.16 `WOW64INFO`（40 B，`include/winternl.h:4411`），存于 `TlsSlots[WOW64_TLS_WOW64INFO]`。
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Wow64Info {
    pub native_system_page_size: u32,
    pub cpu_flags: u32,
    pub wow64_execute_flags: u32,
    pub unknown: u32,
    pub section_handle: u64,
    pub cross_process_work_list: u64,
    pub native_machine_type: u16,
    pub emulated_machine_type: u16,
    pub _pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SystemCpuInformation {
    pub processor_architecture: u16,
    pub processor_level: u16,
    pub processor_revision: u16,
    pub maximum_processors: u16,
    pub processor_feature_bits: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ThreadBasicInformation {
    pub exit_status: i32,
    pub _pad: u32,
    pub teb_base_address: u64,
    pub unique_process: u64,
    pub unique_thread: u64,
    pub affinity_mask: u64,
    pub priority: i32,
    pub base_priority: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SystemBasicInformation {
    pub reserved: u32,
    pub timer_resolution: u32,
    pub page_size: u32,
    pub number_of_physical_pages: u32,
    pub lowest_physical_page_number: u32,
    pub highest_physical_page_number: u32,
    pub allocation_granularity: u32,
    pub _pad: u32,
    pub minimum_user_mode_address: u64,
    pub maximum_user_mode_address: u64,
    pub active_processors_affinity_mask: u64,
    pub number_of_processors: i8,
    pub _tail_pad: [u8; 7],
}

/// `asl.xtajit64.dll` 线程私有状态（`view` 位于偏移 0 即 `EXECUTION_ENTER_PACKED` `x22`）。
#[repr(C, align(16))]
#[derive(Default)]
pub struct Arm64EcThreadState {
    pub view: ExecutionStateView,
    pub _pad: u64,
    pub registers: ExecutionRegisters,
    pub segments: ExecutionSegments,
    pub floating_point: ExecutionFloatingPoint,
    /// EntryThunk 协作挂起恢复元数据：`[target_x9, branch_x17, lr_x30, x4_delta]`。
    pub suspend_native: [u64; 4],
    /// Wine 11.16 `ntdll.so` 不分配 `ChpeV2CpuAreaInfo.SuspendDoorbell`，由 `ThreadInit` 指向此处。
    pub doorbell: u32,
    pub _doorbell_pad: [u32; 3],
}

impl Arm64EcThreadState {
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
#[derive(Default)]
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

    assert!(size_of::<ContextEx>() == 32);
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
    assert!(offset_of!(Wow64Info, cpu_flags) == 0x04);
    assert!(size_of::<Wow64Info>() == 40);
    assert!(size_of::<SystemCpuInformation>() == 12);
    assert!(offset_of!(ThreadBasicInformation, teb_base_address) == 0x08);
    assert!(size_of::<ThreadBasicInformation>() == 0x30);
    assert!(offset_of!(SystemBasicInformation, minimum_user_mode_address) == 0x20);
    assert!(offset_of!(SystemBasicInformation, maximum_user_mode_address) == 0x28);
    assert!(size_of::<SystemBasicInformation>() == 0x40);

    assert!(offset_of!(Arm64EcThreadState, view) == 0x000);
    assert!(offset_of!(Arm64EcThreadState, registers) == 0x030);
    assert!(offset_of!(Arm64EcThreadState, segments) == 0x2c0);
    assert!(offset_of!(Arm64EcThreadState, floating_point) == 0x2e0);
    assert!(offset_of!(Arm64EcThreadState, suspend_native) == 0x380);
    assert!(offset_of!(Arm64EcThreadState, doorbell) == 0x3a0);
    assert!(size_of::<Arm64EcThreadState>() == 0x3b0);
};
