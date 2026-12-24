//! `EXECUTION_ENTER_PACKED`、`native_code_bitmap` 与 `ExecutionStateView.doorbell` 原生热/冷路径验收：
//! 在进程内直接运行于 `qemu-aarch64` 与真机，覆盖零 GPR/XMM 拷贝快切、4 B `MXCSR` 写回、
//! `VEX128` 高位清零、稀疏位图缺页回退、冷退全量落盘、门铃早退与 `Writebacks` 写故障路径。
use super::*;
use crate::{
    execution::ExecutionBinding,
    runtime::{JumpTables, files::Table, gate::Gate, memory::AddressSpace},
};
use asl_abi_shim::{
    EXECUTION_ENTER, EXECUTION_ENTER_PACKED, EXECUTION_ISA_X64, EXECUTION_VIEW_ZERO_X87,
    EXECUTION_VIEW_ZERO_YMM, ExecutionConfig, ExecutionEvent, ExecutionExit,
    ExecutionFloatingPoint, ExecutionRegisters, ExecutionSegments, ExecutionStateView,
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
const LAST: u64 = 0xd000;
const BITMAP: u64 = 0x1_0000;
const NATIVE_TARGET: u64 = 0x1_2000;
// 指向未映射的稀疏位图页（BITMAP + PAGE 对应 guest VA >= 0x800_0000）：使用超出 1 页位图的
// 映射内地址测试位图缺页按 0 处理（BITMAP=0x1_0000 不映射，先测稀疏，再映射测试置位）。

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
        Self {
            space,
            tables,
            arena,
            published: Vec::new(),
            thread,
        }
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
        state.gpr[0] = 0x10; // RAX
        state.gpr[1] = NATIVE_TARGET; // RCX = jump target
        state.gpr[2] = 0x22; // RDX
        state.gpr[7] = MXCSR_SLOT; // RDI = [mxcsr]
        state.gpr[15] = 0x1515_1515; // R15
        state.gpr[18] = 0x1818_1818; // TEB (preserved)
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
fn packed_native_target_preserves_regs_mxcsr_ymm_doorbell_and_fault_paths() {
    let mut fixture = PackedFixture::new();
    fixture.write(REGISTERS, ExecutionRegisters::default().as_bytes());
    fixture.write(SEGMENTS, ExecutionSegments::default().as_bytes());
    fixture.write(FLOATING, ExecutionFloatingPoint::default().as_bytes());
    fixture.write(DOORBELL, &0u32.to_le_bytes());
    fixture.write(MXCSR_SLOT, &0xdf80u32.to_le_bytes());
    let view = ExecutionStateView {
        registers: REGISTERS,
        segments: SEGMENTS,
        floating_point: FLOATING,
        flags: EXECUTION_VIEW_ZERO_YMM | EXECUTION_VIEW_ZERO_X87,
        doorbell: DOORBELL,
    };
    fixture.write(VIEW, view.as_bytes());
    fixture.publish(Source::new(Isa::A64, LAST, &0xd420_0000u32.to_le_bytes()[..]).unwrap());
    let enter = fixture.publish_entry(EXECUTION_ENTER);
    let packed = fixture.publish_entry(EXECUTION_ENTER_PACKED);
    let features = AtomicU32::new(0);

    // 1. 稀疏未映射位图页：shim_native_check_guarded 缺页安全视为 0，保持原 ExitKind::Jump 回 Rust。
    fixture.publish_x64(CALLEE, &[0x0f, 0xae, 0x17, 0x48, 0x01, 0xd0, 0xff, 0xe1]);
    let mut sparse = fixture.packed_caller(CALLEE, &features);
    assert_eq!(
        fixture.execute(&packed, &mut sparse),
        Stop::Boundary(ExitKind::Jump)
    );
    assert_eq!(
        (sparse.isa(), sparse.pc, sparse.gpr[0]),
        (Isa::X64, NATIVE_TARGET, 0x32)
    );

    // 2. 映射位图页并置位 NATIVE_TARGET：ldmxcsr [rdi]; add rax, rdx; jmp rcx 纯汇编直返 A64。
    let rw = (libc::PROT_READ | libc::PROT_WRITE) as u64;
    let anon = (libc::MAP_FIXED | libc::MAP_PRIVATE | libc::MAP_ANONYMOUS) as u64;
    // SAFETY: 夹具独占窗口。
    unsafe { fixture.space.map([BITMAP, PAGE, rw, anon, 0, 0]) }.unwrap();
    let byte_off = NATIVE_TARGET >> 15;
    let bit = 1u8 << ((NATIVE_TARGET >> 12) & 7);
    fixture.write(BITMAP + byte_off, &[bit]);
    fixture.write(FLOATING, ExecutionFloatingPoint::default().as_bytes());

    let mut state = fixture.packed_caller(CALLEE, &features);
    let saved_sp = state.sp;
    let saved_fpcr = state.fpcr;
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
            0x202,
            VIEW
        )
    );
    assert_eq!((state.gpr[0], state.gpr[15]), (0x32, 0x1515_1515));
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
        0xdf80,
        "LDMXCSR must be written back even with ZERO_X87 && !FEATURE_X87"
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

    // 4. 冷退（SYSCALL）：全量状态落盘至 ExecutionStateView，按 packed 约定返回。
    let syscall_pc = CALLEE + 0x80;
    fixture.publish_x64(syscall_pc, &[0x48, 0x83, 0xc0, 0x05, 0x0f, 0x05]);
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
            state.gpr[22]
        ),
        (libc::SIGTRAP, LAST, ExecutionExit::Syscall as u64, 0, VIEW)
    );
    let dumped: ExecutionRegisters = fixture.read(REGISTERS);
    assert_eq!(
        (dumped.gpr[0], dumped.pc, dumped.vectors[0]),
        (0x15, syscall_pc + 6, [0x33; 16])
    );

    // 5. 只读 STATE 页触发 shim_interwork_leave_native_guarded 故障 -> Boundary(ExecutionNativeTarget)，
    //    随后验证 Gate::leave 的 AccessFault（Writebacks）与恢复写权限后的 packed 恢复。
    // SAFETY: 尚无运行中执行者，夹具独占 STATE 页。
    unsafe { fixture.space.protect(STATE, PAGE, libc::PROT_READ) }.unwrap();
    let mut faulted = fixture.packed_caller(CALLEE, &features);
    assert_eq!(
        fixture.execute(&packed, &mut faulted),
        Stop::Boundary(ExitKind::ExecutionNativeTarget)
    );
    assert_eq!(
        (faulted.isa(), faulted.pc, faulted.gpr[0]),
        (Isa::X64, NATIVE_TARGET, 0x32)
    );
    assert_eq!(faulted.execution.packed, VIEW);
    let event = ExecutionEvent {
        exit: ExecutionExit::NativeTarget,
        detail: NATIVE_TARGET,
    };
    // SAFETY: 当前线程已安装信号处置并持有窗口。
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
            faulted.gpr[22],
            faulted.gpr[0],
            faulted.q[0]
        ),
        (
            Isa::A64,
            LAST,
            ExecutionExit::NativeTarget as u64,
            NATIVE_TARGET,
            VIEW,
            0x32,
            [0x33; 16]
        )
    );

    // 6. doorbell != 0：packed 热路径、Gate::enter_packed 冷路径与常规 enter 均零副作用退回 Retry。
    fixture.write(DOORBELL, &1u32.to_le_bytes());
    fixture.write(REGISTERS, ExecutionRegisters::default().as_bytes());
    let mut db = fixture.packed_caller(syscall_pc, &features);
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
        (0xabcd, syscall_pc, 0x202)
    );

    let mut cold = fixture.packed_caller(CALLEE, &features);
    cold.gpr[0] = 0x55aa;
    cold.window_base = fixture.base();
    // SAFETY: 当前线程已安装信号处置并持有窗口。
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

    let mut normal = frame(Isa::A64);
    normal.pc = IMAGE + EXECUTION_ENTER as u64;
    normal.sp = STATE + 0x900;
    normal.gpr[0] = VIEW;
    normal.gpr[30] = LAST;
    normal.window_size = CAPACITY as u64;
    normal.x64_features = std::ptr::from_ref(&features) as u64;
    let Stop::Fault(fault) = fixture.execute(&enter, &mut normal) else {
        panic!("normal enter doorbell Retry must reach caller BRK");
    };
    assert_eq!(
        (fault.signal(), normal.pc, normal.gpr[0], normal.gpr[1]),
        (libc::SIGTRAP, LAST, ExecutionExit::Retry as u64, 0)
    );
}
