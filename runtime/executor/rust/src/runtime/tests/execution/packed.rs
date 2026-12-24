//! `EXECUTION_ENTER_PACKED`、`native_code_bitmap` 与 `ExecutionStateView.doorbell` 原生热/冷路径验收：
//! 在进程内直接运行于 `qemu-aarch64` 与真机，覆盖零 GPR/XMM 拷贝快切、延迟标志物化、4 B `MXCSR`、
//! `VEX128` 高位清零、稀疏位图缺页、冷退全量落盘（含 `R14`/`RCX`/`R11`/`RFLAGS`）、门铃早退、
//! 非 packed `NativeTarget`、罕见延迟标志、写故障回退与 `EXECUTION_CALLBACK_RETURN` 回退。
use super::*;
use crate::{
    execution::ExecutionBinding,
    runtime::{JumpTables, files::Table, gate::Gate, memory::AddressSpace},
    state::ExecutionCall,
};
use asl_abi_shim::{
    EXECUTION_CALL, EXECUTION_CALLBACK_RETURN, EXECUTION_ENTER, EXECUTION_ENTER_PACKED,
    EXECUTION_ISA_X64, EXECUTION_VIEW_ZERO_X87, EXECUTION_VIEW_ZERO_YMM, ExecutionConfig,
    ExecutionEvent, ExecutionExit, ExecutionFloatingPoint, ExecutionRegisters, ExecutionSegments,
    ExecutionStateView,
};
use std::sync::{
    Arc,
    atomic::{AtomicU32, Ordering},
};
use zerocopy::{FromBytes, IntoBytes};

const PAGE: u64 = 4096;
const CAPACITY: usize = 32 * PAGE as usize;
const IMAGE: u64 = 0x2000;
const CALLEE: u64 = 0x5000;
const STATE: u64 = 0x8000;
const REGISTERS: u64 = STATE;
const SEGMENTS: u64 = STATE + 0x300;
const FLOATING: u64 = STATE + 0x400;
const VIEW: u64 = STATE + 0x500;
const DOORBELL: u64 = STATE + 0x600;
const MXCSR_SLOT: u64 = STATE + 0x620;
const X64_STACK: u64 = STATE + 0xd00;
const LAST: u64 = 0xd000;
const BITMAP: u64 = 0x1_0000;
const NATIVE_TARGET: u64 = 0x1_2000;

// 0x10 - 0x22 = -0x12 (低字节 0xee 含 6 个 1 -> PF=1)：CF(0)|保留(1)|PF(2)|AF(4)|SF(7)|IF(9) = 0x297。
const EXPECTED_SUB_RAX: u64 = 0x10u64.wrapping_sub(0x22);
const EXPECTED_SUB_RFLAGS: u64 = 0x297;

struct PackedFixture {
    space: AddressSpace,
    tables: Arc<JumpTables>,
    arena: Arena,
    published: Vec<Arc<Executable>>,
    thread: ExecutionThread,
}

impl PackedFixture {
    fn new() -> Self {
        let mut space = AddressSpace::new(
            CAPACITY,
            (1 << 47)..(1 << 47) + 2 * PAGE,
            Arc::new(Table::default()),
        )
        .unwrap();
        let rw = (libc::PROT_READ | libc::PROT_WRITE) as u64;
        let anon = (libc::MAP_FIXED | libc::MAP_PRIVATE | libc::MAP_ANONYMOUS) as u64;
        // SAFETY: 夹具独占本地址空间，尚无运行中执行者。
        unsafe {
            space.map([STATE, PAGE, rw, anon, 0, 0]).unwrap();
        }
        let tables = Arc::new(JumpTables::new().unwrap());
        let arena = Arena::linked(256 * 1024, Arc::clone(&tables)).unwrap();
        let thread = ExecutionThread::new().unwrap();
        let mut fixture = Self {
            space,
            tables,
            arena,
            published: Vec::new(),
            thread,
        };
        fixture.write(REGISTERS, ExecutionRegisters::default().as_bytes());
        fixture.write(SEGMENTS, ExecutionSegments::default().as_bytes());
        fixture.write(FLOATING, ExecutionFloatingPoint::default().as_bytes());
        fixture.write(DOORBELL, &0u32.to_le_bytes());
        fixture.write(MXCSR_SLOT, &0xdf80u32.to_le_bytes());
        fixture.write(VIEW, Self::default_view().as_bytes());
        fixture.publish(Source::new(Isa::A64, LAST, &0xd420_0000u32.to_le_bytes()[..]).unwrap());
        fixture
    }

    fn default_view() -> ExecutionStateView {
        ExecutionStateView {
            registers: REGISTERS,
            segments: SEGMENTS,
            floating_point: FLOATING,
            flags: EXECUTION_VIEW_ZERO_YMM | EXECUTION_VIEW_ZERO_X87,
            doorbell: DOORBELL,
        }
    }

    fn map_native_bitmap(&mut self) {
        let rw = (libc::PROT_READ | libc::PROT_WRITE) as u64;
        let anon = (libc::MAP_FIXED | libc::MAP_PRIVATE | libc::MAP_ANONYMOUS) as u64;
        // SAFETY: 夹具独占窗口。
        unsafe { self.space.map([BITMAP, PAGE, rw, anon, 0, 0]) }.unwrap();
        let byte_off = NATIVE_TARGET >> 15;
        let bit = 1u8 << ((NATIVE_TARGET >> 12) & 7);
        self.write(BITMAP + byte_off, &[bit]);
    }

    fn base(&self) -> u64 {
        self.space.window_base().unwrap()
    }

    fn write(&self, addr: u64, bytes: &[u8]) {
        // SAFETY: 调用方确保 `addr..addr+bytes.len()` 位于已映射可写 guest 页内。
        unsafe {
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                (self.base() + addr) as *mut u8,
                bytes.len(),
            );
        }
    }

    fn read<T: FromBytes>(&self, addr: u64) -> T {
        let mut bytes = vec![0u8; size_of::<T>()];
        // SAFETY: 调用方确保 `addr..addr+size_of::<T>()` 位于已映射可读 guest 页内。
        unsafe {
            std::ptr::copy_nonoverlapping(
                (self.base() + addr) as *const u8,
                bytes.as_mut_ptr(),
                bytes.len(),
            );
        }
        T::read_from_bytes(&bytes).unwrap()
    }

    fn publish(&mut self, source: Source) -> Arc<Executable> {
        let artifact = Compiler::compile(source, target()).unwrap();
        let code = self.arena.publish(&artifact).unwrap();
        if code.native_entry() != 0 {
            self.arena
                .admit(code.isa(), code.entry(), code.native_entry())
                .unwrap();
        }
        self.published.push(Arc::clone(&code));
        code
    }

    fn publish_entry(&mut self, offset: usize) -> Arc<Executable> {
        let config = ExecutionConfig {
            isa: EXECUTION_ISA_X64,
            native_code_bitmap: BITMAP,
            ..ExecutionConfig::default()
        };
        let binding = ExecutionBinding::at(IMAGE, offset as u64, &config).unwrap();
        self.publish(Source::for_execution_entry(IMAGE + offset as u64, binding).unwrap())
    }

    fn publish_x64(&mut self, pc: u64, bytes: &[u8]) -> Arc<Executable> {
        self.publish(Source::new(Isa::X64, pc, bytes).unwrap())
    }

    fn execute(&mut self, entry: &Executable, state: &mut Frame) -> Stop {
        let base = self.base();
        // SAFETY: 夹具独占窗口、产物与跳转表。
        unsafe {
            self.thread
                .execute(entry, state, base, Some(&self.tables))
                .unwrap()
        }
    }

    fn packed_caller(&self, pc: u64, features: &AtomicU32) -> Frame {
        let mut state = frame(Isa::A64);
        state.pc = IMAGE + EXECUTION_ENTER_PACKED as u64;
        state.sp = STATE + 0x900;
        state.gpr[0] = 0x10;
        state.gpr[1] = NATIVE_TARGET;
        state.gpr[2] = 0x22;
        state.gpr[7] = MXCSR_SLOT;
        state.gpr[11] = 0xbbbb_bbbb;
        state.gpr[14] = 0x1414_1414;
        state.gpr[15] = 0x1515_1515;
        state.gpr[18] = 0x1818_1818;
        state.gpr[20] = pc;
        state.gpr[21] = 0x202;
        state.gpr[22] = VIEW;
        state.gpr[27] = 0x2727_2727;
        state.gpr[28] = 0x2828_2828;
        state.gpr[30] = LAST;
        state.q[0] = [0x33; 16];
        state.q[15] = [0x77; 16];
        state.window_size = CAPACITY as u64;
        state.x64_features = std::ptr::from_ref(features) as u64;
        state.native_code_bitmap = BITMAP;
        state
    }
}

#[test]
fn packed_native_target_sparse_bitmap_flags_mxcsr_and_vex_zero_ymm() {
    let mut fixture = PackedFixture::new();
    let packed = fixture.publish_entry(EXECUTION_ENTER_PACKED);
    let features = AtomicU32::new(0);
    // ldmxcsr [rdi]; sub rax, rdx; jmp rcx（验证 RFLAGS 真实变化至 0x293）
    fixture.publish_x64(CALLEE, &[0x0f, 0xae, 0x17, 0x48, 0x29, 0xd0, 0xff, 0xe1]);

    // 1. 未映射稀疏位图页安全视为 0，保持原 ExitKind::Jump 回 Rust。
    let mut sparse = fixture.packed_caller(CALLEE, &features);
    assert_eq!(
        fixture.execute(&packed, &mut sparse),
        Stop::Boundary(ExitKind::Jump)
    );
    assert_eq!(
        (sparse.isa(), sparse.pc, sparse.gpr[0]),
        (Isa::X64, NATIVE_TARGET, EXPECTED_SUB_RAX)
    );

    // 2. 映射并置位 NATIVE_TARGET：纯汇编零拷贝直返 A64，物化延迟标志并写回 4 B MXCSR。
    fixture.map_native_bitmap();
    fixture.write(FLOATING, ExecutionFloatingPoint::default().as_bytes());
    let mut state = fixture.packed_caller(CALLEE, &features);
    let (saved_sp, saved_fpcr) = (state.sp, state.fpcr);
    let Stop::Fault(fault) = fixture.execute(&packed, &mut state) else {
        panic!("packed NativeTarget must reach caller BRK: {state:?}");
    };
    assert_eq!(
        (fault.signal(), state.isa(), state.pc),
        (libc::SIGTRAP, Isa::A64, LAST)
    );
    assert_eq!(
        (state.gpr[19], state.gpr[20], state.gpr[21], state.gpr[22]),
        (
            ExecutionExit::NativeTarget as u64,
            NATIVE_TARGET,
            EXPECTED_SUB_RFLAGS,
            VIEW
        )
    );
    assert_eq!(
        (state.gpr[0], state.gpr[14], state.gpr[15]),
        (EXPECTED_SUB_RAX, 0x1414_1414, 0x1515_1515)
    );
    assert_eq!(
        (
            state.gpr[18],
            state.gpr[27],
            state.gpr[28],
            state.sp,
            state.fpcr
        ),
        (0x1818_1818, 0x2727_2727, 0x2828_2828, saved_sp, saved_fpcr)
    );
    assert_eq!((state.q[0], state.q[15]), ([0x33; 16], [0x77; 16]));
    assert_eq!(
        fixture.read::<ExecutionFloatingPoint>(FLOATING).mxcsr,
        0xdf80
    );

    // 3. FEATURE_YMM 置位时，VEX128（vmovdqa xmm0, xmm0）清零 YMM0 高 128 位并写回视图。
    features.store(u32::from(Frame::X64_FEATURE_YMM), Ordering::Release);
    let mut regs = ExecutionRegisters::default();
    regs.vectors[16] = [0xee; 16];
    fixture.write(REGISTERS, regs.as_bytes());
    let vex_pc = CALLEE + 0x40;
    fixture.publish_x64(vex_pc, &[0xc5, 0xf9, 0x6f, 0xc0, 0xff, 0xe1]);
    let mut state = fixture.packed_caller(vex_pc, &features);
    let Stop::Fault(fault) = fixture.execute(&packed, &mut state) else {
        panic!("packed VEX128 NativeTarget must reach caller BRK");
    };
    assert_eq!(
        (fault.signal(), state.gpr[19]),
        (libc::SIGTRAP, ExecutionExit::NativeTarget as u64)
    );
    assert_eq!(
        fixture.read::<ExecutionRegisters>(REGISTERS).vectors[16],
        [0; 16]
    );
}

#[test]
fn packed_cold_syscall_updates_rcx_r11_rflags_and_preserves_r14() {
    let mut fixture = PackedFixture::new();
    let packed = fixture.publish_entry(EXECUTION_ENTER_PACKED);
    let features = AtomicU32::new(0);
    // sub rax, rdx; syscall（验证物化 RFLAGS、更新 RCX/R11 且保留活寄存器 R14）
    let syscall_pc = CALLEE + 0x80;
    fixture.publish_x64(syscall_pc, &[0x48, 0x29, 0xd0, 0x0f, 0x05]);

    let mut state = fixture.packed_caller(syscall_pc, &features);
    let Stop::Fault(fault) = fixture.execute(&packed, &mut state) else {
        panic!("packed SYSCALL cold exit must reach caller BRK");
    };
    assert_eq!(
        (
            fault.signal(),
            state.pc,
            state.gpr[19],
            state.gpr[20],
            state.gpr[21],
            state.gpr[22]
        ),
        (
            libc::SIGTRAP,
            LAST,
            ExecutionExit::Syscall as u64,
            0,
            EXPECTED_SUB_RFLAGS,
            VIEW
        )
    );
    assert_eq!(
        (state.gpr[0], state.gpr[1], state.gpr[11], state.gpr[14]),
        (
            EXPECTED_SUB_RAX,
            syscall_pc + 5,
            EXPECTED_SUB_RFLAGS,
            0x1414_1414
        )
    );
    let dumped: ExecutionRegisters = fixture.read(REGISTERS);
    assert_eq!(
        (
            dumped.gpr[0],
            dumped.gpr[1],
            dumped.gpr[11],
            dumped.gpr[14],
            dumped.flags,
            dumped.pc,
            dumped.vectors[0]
        ),
        (
            EXPECTED_SUB_RAX,
            syscall_pc + 5,
            EXPECTED_SUB_RFLAGS,
            0x1414_1414,
            EXPECTED_SUB_RFLAGS,
            syscall_pc + 5,
            [0x33; 16]
        )
    );
}

#[test]
fn packed_write_fault_unpacked_native_target_and_rare_flags_fallback() {
    let mut fixture = PackedFixture::new();
    fixture.map_native_bitmap();
    let enter = fixture.publish_entry(EXECUTION_ENTER);
    let packed = fixture.publish_entry(EXECUTION_ENTER_PACKED);
    let features = AtomicU32::new(0);
    // sub rax, rdx; jmp rcx
    fixture.publish_x64(CALLEE, &[0x48, 0x29, 0xd0, 0xff, 0xe1]);
    // shl rax, 1; jmp rcx（SHL 产生罕见延迟标志，触发 shim_interwork_leave_native_slow）
    let rare_pc = CALLEE + 0x40;
    fixture.publish_x64(rare_pc, &[0x48, 0xd1, 0xe0, 0xff, 0xe1]);

    // 1. 只读 STATE 触发 shim_interwork_leave_native_guarded 故障 -> Boundary(ExecutionNativeTarget)。
    // SAFETY: 夹具独占 STATE 页。
    unsafe { fixture.space.protect(STATE, PAGE, libc::PROT_READ) }.unwrap();
    let mut faulted = fixture.packed_caller(CALLEE, &features);
    assert_eq!(
        fixture.execute(&packed, &mut faulted),
        Stop::Boundary(ExitKind::ExecutionNativeTarget)
    );
    assert_eq!(
        (faulted.isa(), faulted.pc, faulted.execution.packed),
        (Isa::X64, NATIVE_TARGET, VIEW)
    );
    let event = ExecutionEvent {
        exit: ExecutionExit::NativeTarget,
        detail: NATIVE_TARGET,
    };
    // SAFETY: 线程已安装信号处置并持有窗口。
    assert!(unsafe { Gate::leave(&mut faulted, event) }.is_err());
    // SAFETY: 恢复 STATE 写权限。
    unsafe {
        fixture
            .space
            .protect(STATE, PAGE, libc::PROT_READ | libc::PROT_WRITE)
    }
    .unwrap();
    // SAFETY: 同上。
    unsafe { Gate::leave(&mut faulted, event) }.unwrap();
    assert_eq!(
        (
            faulted.isa(),
            faulted.pc,
            faulted.gpr[19],
            faulted.gpr[20],
            faulted.gpr[21],
            faulted.gpr[22]
        ),
        (
            Isa::A64,
            LAST,
            ExecutionExit::NativeTarget as u64,
            NATIVE_TARGET,
            EXPECTED_SUB_RFLAGS,
            VIEW
        )
    );

    // 2. 非 packed EXECUTION_ENTER 命中 native_code_bitmap -> .Lleave_native_unpacked。
    let mut regs = ExecutionRegisters::default();
    regs.gpr[0] = 0x10;
    regs.gpr[1] = NATIVE_TARGET;
    regs.gpr[2] = 0x22;
    regs.flags = 0x202;
    regs.pc = CALLEE;
    fixture.write(REGISTERS, regs.as_bytes());
    let mut unpacked = frame(Isa::A64);
    unpacked.pc = IMAGE + EXECUTION_ENTER as u64;
    unpacked.sp = STATE + 0x900;
    unpacked.gpr[0] = VIEW;
    unpacked.gpr[30] = LAST;
    unpacked.window_size = CAPACITY as u64;
    unpacked.x64_features = std::ptr::from_ref(&features) as u64;
    unpacked.native_code_bitmap = BITMAP;
    let Stop::Fault(fault) = fixture.execute(&enter, &mut unpacked) else {
        panic!("unpacked NativeTarget must reach caller BRK");
    };
    assert_eq!(
        (
            fault.signal(),
            unpacked.pc,
            unpacked.gpr[0],
            unpacked.gpr[1]
        ),
        (
            libc::SIGTRAP,
            LAST,
            ExecutionExit::NativeTarget as u64,
            NATIVE_TARGET
        )
    );
    let dumped: ExecutionRegisters = fixture.read(REGISTERS);
    assert_eq!(
        (dumped.gpr[0], dumped.flags, dumped.pc),
        (EXPECTED_SUB_RAX, EXPECTED_SUB_RFLAGS, NATIVE_TARGET)
    );

    // 3. 罕见延迟标志（SHL）触发 shim_interwork_leave_native_slow。
    let mut rare = fixture.packed_caller(rare_pc, &features);
    assert_eq!(
        fixture.execute(&packed, &mut rare),
        Stop::Boundary(ExitKind::ExecutionNativeTarget)
    );
    assert_eq!(
        (rare.isa(), rare.pc, rare.gpr[0]),
        (Isa::X64, NATIVE_TARGET, 0x20)
    );
}

#[test]
fn doorbell_retry_across_packed_normal_call_readonly_and_syscall_resume() {
    let mut fixture = PackedFixture::new();
    let enter = fixture.publish_entry(EXECUTION_ENTER);
    let packed = fixture.publish_entry(EXECUTION_ENTER_PACKED);
    let call = fixture.publish_entry(EXECUTION_CALL);
    let features = AtomicU32::new(0);
    fixture.write(DOORBELL, &1u32.to_le_bytes());

    // 1. packed 热路径门铃早退：实时寄存器落盘至 REGISTERS 后返 Retry。
    let mut db = fixture.packed_caller(CALLEE, &features);
    db.gpr[0] = 0xabcd;
    let Stop::Fault(fault) = fixture.execute(&packed, &mut db) else {
        panic!("packed doorbell Retry must reach caller BRK");
    };
    assert_eq!(
        (fault.signal(), db.pc, db.gpr[19], db.gpr[20], db.gpr[22]),
        (libc::SIGTRAP, LAST, ExecutionExit::Retry as u64, 0, VIEW)
    );
    let dumped: ExecutionRegisters = fixture.read(REGISTERS);
    assert_eq!(
        (dumped.gpr[0], dumped.pc, dumped.flags),
        (0xabcd, CALLEE, 0x202)
    );

    // 2. .Lpacked_doorbell_retry 写故障：保留完整调用方寄存器与原始 NZCV 退回 _slow。
    // SAFETY: 夹具独占 STATE 页。
    unsafe { fixture.space.protect(STATE, PAGE, libc::PROT_READ) }.unwrap();
    let mut ro = fixture.packed_caller(CALLEE, &features);
    ro.gpr[0] = 0x9999;
    ro.flags = 0xa000_0000;
    assert_eq!(
        fixture.execute(&packed, &mut ro),
        Stop::Boundary(ExitKind::ExecutionEnterPacked)
    );
    assert_eq!(
        (
            ro.isa(),
            ro.gpr[0],
            ro.gpr[14],
            ro.gpr[20],
            ro.gpr[21],
            ro.gpr[22],
            ro.flags
        ),
        (
            Isa::A64,
            0x9999,
            0x1414_1414,
            CALLEE,
            0x202,
            VIEW,
            0xa000_0000
        )
    );
    // SAFETY: 恢复 STATE 写权限。
    unsafe {
        fixture
            .space
            .protect(STATE, PAGE, libc::PROT_READ | libc::PROT_WRITE)
    }
    .unwrap();

    // 3. Gate::enter_packed 冷路径、常规 EXECUTION_ENTER 与 EXECUTION_CALL 门铃早退。
    let mut cold = fixture.packed_caller(CALLEE, &features);
    cold.gpr[0] = 0x55aa;
    cold.window_base = fixture.base();
    // SAFETY: 线程已安装信号处置并持有窗口。
    unsafe { Gate::enter_packed(&mut cold) }.unwrap();
    assert_eq!(
        (
            cold.isa(),
            cold.pc,
            cold.gpr[19],
            cold.gpr[20],
            cold.gpr[22]
        ),
        (Isa::A64, LAST, ExecutionExit::Retry as u64, 0, VIEW)
    );
    assert_eq!(fixture.read::<ExecutionRegisters>(REGISTERS).gpr[0], 0x55aa);

    let mut regs = ExecutionRegisters::default();
    regs.gpr[4] = X64_STACK;
    fixture.write(REGISTERS, regs.as_bytes());
    fixture.write(X64_STACK - 8, &0xdead_beefu64.to_le_bytes());
    for (entry, x0, x1) in [(&enter, VIEW, 0), (&call, CALLEE, VIEW)] {
        let mut st = frame(Isa::A64);
        st.pc = entry.entry();
        st.sp = STATE + 0x900;
        st.gpr[0] = x0;
        st.gpr[1] = x1;
        st.gpr[30] = LAST;
        st.window_size = CAPACITY as u64;
        st.x64_features = std::ptr::from_ref(&features) as u64;
        let Stop::Fault(fault) = fixture.execute(entry, &mut st) else {
            panic!("doorbell Retry must reach caller BRK");
        };
        assert_eq!(
            (fault.signal(), st.pc, st.gpr[0], st.gpr[1]),
            (libc::SIGTRAP, LAST, ExecutionExit::Retry as u64, 0)
        );
    }
    assert_eq!(
        fixture.read::<u64>(X64_STACK - 8),
        0xdead_beef,
        "EXECUTION_CALL doorbell early return must not push sentinel to x64 stack"
    );

    // 4. Gate::syscall_resume 门铃早退：仅写回 RAX，无需读 segments/floating_point。
    let mut saved_call = ExecutionCall::default();
    saved_call.state = ExecutionStateView {
        registers: REGISTERS,
        segments: 0,
        floating_point: 0,
        flags: 0,
        doorbell: DOORBELL,
    };
    saved_call.resume.pc = LAST;
    saved_call.resume.sp = STATE + 0x900;
    let sp_rec = STATE + 0xa00;
    fixture.write(sp_rec, saved_call.as_bytes());
    let mut resume = frame(Isa::A64);
    resume.sp = sp_rec;
    resume.gpr[0] = 0x7777;
    resume.window_base = fixture.base();
    resume.window_size = CAPACITY as u64;
    resume.allowed_isa = EXECUTION_ISA_X64;
    // SAFETY: 线程已安装信号处置并持有窗口。
    unsafe { Gate::syscall_resume(&mut resume) }.unwrap();
    assert_eq!(
        (resume.isa(), resume.pc, resume.gpr[0], resume.gpr[1]),
        (Isa::A64, LAST, ExecutionExit::Retry as u64, 0)
    );
    assert_eq!(fixture.read::<ExecutionRegisters>(REGISTERS).gpr[0], 0x7777);
}

#[test]
fn packed_callback_return_routes_to_slow_path() {
    let mut fixture = PackedFixture::new();
    let packed = fixture.publish_entry(EXECUTION_ENTER_PACKED);
    let _cb_ret = fixture.publish_entry(EXECUTION_CALLBACK_RETURN);
    let features = AtomicU32::new(0);
    // jmp rcx（rcx 指向 IMAGE + EXECUTION_CALLBACK_RETURN）
    fixture.publish_x64(CALLEE, &[0xff, 0xe1]);

    let mut state = fixture.packed_caller(CALLEE, &features);
    state.gpr[1] = IMAGE + EXECUTION_CALLBACK_RETURN as u64;
    assert_eq!(
        fixture.execute(&packed, &mut state),
        Stop::Boundary(ExitKind::ExecutionCallbackReturn)
    );
    assert_eq!(
        (state.isa(), state.execution.packed, state.gpr[14]),
        (Isa::X64, VIEW, 0x1414_1414)
    );
}
