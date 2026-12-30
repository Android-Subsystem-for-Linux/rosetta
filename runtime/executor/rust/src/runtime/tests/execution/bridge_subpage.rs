//! 16 KiB `page_table` 模式下的单字节 `INT3` 桥接调用回归（直接在 `shim_qemu_runtime_test` 中执行）：
//! - Uniform 跨 4 KiB 边界热路径（`resume_sp - 560` 与 `view.registers` 同跨 4 KiB 边界）；
//! - M2 Mixed 只读 `bridge_cache`（主窗口 `PROT_NONE`）经 `ExecutionBridgeCall` + `Gate::bridge_call`
//!   命中与未命中；
//! - M2 Mixed 跨 4 KiB 栈记录写与折叠 `INTERWORK_BRIDGE_DIRECT` 回退 `Gate::bridge_call`。
use super::*;
use crate::{
    execution::ExecutionBinding,
    frontend::Block,
    runtime::{
        Arena, JumpTables,
        files::Table,
        gate::Gate,
        memory::{AddressSpace, subpage::SubpageTable},
    },
    soft_mmu::{PTE_ALIAS_RESIDENT, PTE_LOGICAL_R, PTE_LOGICAL_W, PTE_MAPPED},
    source::{Bridge, Reads},
    target::{A64Features, X64AddressWidth},
};
use asl_abi_shim::{
    EXECUTION_BRIDGE_SLOTS, EXECUTION_ENTER, EXECUTION_ISA_X64, EXECUTION_RETURN, ExecutionBridge,
    ExecutionBridgeCache, ExecutionConfig, ExecutionExit, ExecutionFloatingPoint,
    ExecutionRegisters, ExecutionSegments, ExecutionStateView,
};
use zerocopy::{FromBytes, FromZeros, IntoBytes};

const PAGE: u64 = 4096;
const CAPACITY: usize = 0x10_0000;
const IMAGE: u64 = 0x8000;
const STATE: u64 = 0x1_0000;
const REGISTERS: u64 = STATE;
const SEGMENTS: u64 = STATE + 0x300;
const FLOATING: u64 = STATE + 0x400;
const VIEW: u64 = STATE + 0x500;
const STACK: u64 = STATE + 0x800;
const CACHE: u64 = 0x4_0000;
const ALIAS_BACKING: u64 = 0x8_0000;
const CALLEE: u64 = 0xc000;
const RESUME: u64 = CALLEE + 0x20;
const TARGET: u64 = 0xd000;
const STOP: u64 = 0xd100;
const ADD_X0_X0_X1: u32 = 0x8b01_0000;
const RET: u32 = 0xd65f_03c0;

struct BridgeFixture {
    space: AddressSpace,
    tables: Arc<JumpTables>,
    arena: Arena,
    published: Vec<Arc<Executable>>,
    thread: ExecutionThread,
}

impl BridgeFixture {
    fn target() -> Target {
        Target::new(
            A64Features::new(false, false),
            A64Features::new(false, false),
        )
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48)
    }

    fn new() -> Self {
        let fd = rustix::fs::memfd_create(c"shim-bridge-subpage", rustix::fs::MemfdFlags::CLOEXEC)
            .unwrap();
        rustix::fs::ftruncate(&fd, CAPACITY as u64).unwrap();
        let files = Arc::new(Table::seeded(1, 1, Arc::new(fd)).unwrap());
        let mut space =
            AddressSpace::new(CAPACITY, (1 << 47)..(1 << 47) + 4 * PAGE, files).unwrap();
        let rw = (libc::PROT_READ | libc::PROT_WRITE) as u64;
        let shared = (libc::MAP_FIXED | libc::MAP_SHARED) as u64;
        // SAFETY: 夹具独占本地址空间，尚无运行中执行者。
        unsafe {
            space.map([0, CAPACITY as u64, rw, shared, 1, 0]).unwrap();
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

    fn publish_artifact(&mut self, artifact: &Artifact) -> Arc<Executable> {
        let code = self.arena.publish(artifact).unwrap();
        if code.native_entry() != 0 {
            self.arena
                .admit(code.isa(), code.entry(), code.native_entry())
                .unwrap();
        }
        self.published.push(Arc::clone(&code));
        code
    }

    fn publish(&mut self, source: Source) -> Arc<Executable> {
        let artifact = Compiler::compile(source, Self::target()).unwrap();
        self.publish_artifact(&artifact)
    }

    fn publish_folded_int3(&mut self) {
        let block = Block::linear(
            Source::new(Isa::X64, CALLEE, vec![0xcc]).unwrap(),
            Self::target().guest_a64(),
        )
        .unwrap()
        .with_reads(
            Reads::new(
                vec![],
                Some(Bridge {
                    pc: CALLEE,
                    target: TARGET,
                    continuation: CALLEE + 1,
                }),
            )
            .unwrap(),
        );
        let artifact = Compiler::compile_block(block, Self::target()).unwrap();
        self.publish_artifact(&artifact);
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
}

fn bridge_regs() -> ExecutionRegisters {
    let mut regs = ExecutionRegisters {
        gpr: std::array::from_fn(|index| 0x100 + index as u64),
        pc: CALLEE,
        ..ExecutionRegisters::default()
    };
    regs.gpr[7] = 11;
    regs.gpr[6] = 31;
    regs.gpr[4] = STACK;
    regs
}

fn setup_bridge_fixture() -> (BridgeFixture, Arc<Executable>, Arc<Executable>, Frame) {
    let mut fixture = BridgeFixture::new();
    let config = ExecutionConfig {
        isa: EXECUTION_ISA_X64,
        bridge_cache: CACHE,
        ..ExecutionConfig::default()
    };
    let binding = ExecutionBinding::at(IMAGE, EXECUTION_ENTER as u64, &config).unwrap();
    let enter = fixture.publish(Source::for_execution_entry(IMAGE, binding).unwrap());
    fixture
        .arena
        .admit(
            Isa::A64,
            IMAGE + EXECUTION_RETURN as u64,
            crate::runtime::asm::interwork_bridge_return(),
        )
        .unwrap();
    fixture.write(SEGMENTS, ExecutionSegments::default().as_bytes());
    fixture.write(
        FLOATING,
        ExecutionFloatingPoint {
            status: 0xffff_0000_037f,
            mxcsr: 0x1f80,
            ..ExecutionFloatingPoint::default()
        }
        .as_bytes(),
    );
    fixture.write(STACK, &RESUME.to_le_bytes());
    fixture.publish(Source::new(Isa::X64, CALLEE + 1, vec![0xc3]).unwrap());
    fixture.publish(Source::new(Isa::X64, RESUME, vec![0x0f, 0x05]).unwrap());
    let slot = (CALLEE >> 2) & (EXECUTION_BRIDGE_SLOTS as u64 - 1);
    let entry = ExecutionBridge {
        pc: CALLEE,
        seq: 0,
        target: TARGET,
        continuation: CALLEE + 1,
    };
    assert!(CACHE + size_of::<ExecutionBridgeCache>() as u64 <= ALIAS_BACKING);
    fixture.write(
        CACHE + slot * size_of::<ExecutionBridge>() as u64,
        entry.as_bytes(),
    );
    let target_bytes: Vec<u8> = [ADD_X0_X0_X1, RET]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    let target_exec = fixture.publish(Source::new(Isa::A64, TARGET, target_bytes).unwrap());
    fixture.publish(Source::new(Isa::A64, STOP, 0xd420_0000u32.to_le_bytes().to_vec()).unwrap());
    let mut caller = frame(Isa::A64);
    caller.pc = IMAGE;
    caller.gpr[0] = VIEW;
    caller.gpr[30] = STOP;
    caller.sp = CAPACITY as u64 - 0x100;
    caller.window_base = fixture.base();
    caller.window_size = CAPACITY as u64;
    (fixture, enter, target_exec, caller)
}

fn assert_returned_42(fixture: &mut BridgeFixture, target_exec: &Executable, state: &mut Frame) {
    let Stop::Fault(fault) = fixture.execute(target_exec, state) else {
        panic!("bridge call must return via EXECUTION_RETURN to caller BRK");
    };
    assert_eq!(
        (fault.signal(), state.pc, state.gpr[0]),
        (libc::SIGTRAP, STOP, ExecutionExit::Syscall as u64)
    );
    assert_eq!(fixture.read::<ExecutionRegisters>(REGISTERS).gpr[0], 42);
}

fn verify_uniform_cross_4k(
    fixture: &mut BridgeFixture,
    enter: &Executable,
    caller: &Frame,
    page_table: &[u64],
) {
    fixture.publish_folded_int3();
    let cross_regs = STATE + 0x1000 - 0x40;
    let view = ExecutionStateView {
        registers: cross_regs,
        segments: SEGMENTS,
        floating_point: FLOATING,
        flags: 0,
        doorbell: 0,
    };
    fixture.write(VIEW, view.as_bytes());
    fixture.write(cross_regs, bridge_regs().as_bytes());
    let mut state = caller.clone();
    state.sp = CAPACITY as u64 - 0x1000 + 0x100;
    state.page_table = page_table.as_ptr() as u64;
    let Stop::Fault(fault) = fixture.execute(enter, &mut state) else {
        panic!("uniform cross-4KiB bridge call must stay on fast path");
    };
    assert_eq!(
        (fault.signal(), state.pc, state.gpr[0]),
        (libc::SIGTRAP, STOP, ExecutionExit::Syscall as u64)
    );
    assert_eq!(fixture.read::<ExecutionRegisters>(cross_regs).gpr[0], 42);
}

fn map_m2_readonly_cache_page(
    fixture: &mut BridgeFixture,
    slot_page: u64,
    page_table: &mut [u64],
) -> (usize, u64) {
    let base = fixture.base();
    let slot_vpn = (slot_page >> 12) as usize;
    let mut page_copy = vec![0u8; PAGE as usize];
    // SAFETY: 夹具独占 guest 窗口，源页当前可读。
    unsafe {
        std::ptr::copy_nonoverlapping(
            (base + slot_page) as *const u8,
            page_copy.as_mut_ptr(),
            PAGE as usize,
        );
    }
    fixture.write(ALIAS_BACKING, &page_copy);
    let host_page = fixture.space.host_page_size();
    let slot_host_page = slot_page & !(host_page - 1);
    let shared = (libc::MAP_FIXED | libc::MAP_SHARED) as u64;
    // SAFETY: 尚无并发执行者；将主窗口置 PROT_NONE 模拟 16 KiB `watch_data` 导致的 M2 Mixed 页。
    unsafe {
        fixture.space.map([
            slot_host_page,
            host_page,
            libc::PROT_NONE as u64,
            shared,
            1,
            slot_host_page,
        ])
    }
    .unwrap();
    page_table[slot_vpn] = SubpageTable::make_pte(
        base,
        slot_vpn,
        Some(base + ALIAS_BACKING),
        PTE_MAPPED | PTE_ALIAS_RESIDENT | PTE_LOGICAL_R,
    );
    (slot_vpn, slot_host_page)
}

fn verify_m2_cache_hit_and_miss(
    fixture: &mut BridgeFixture,
    enter: &Executable,
    target_exec: &Executable,
    caller: &Frame,
    page_table: &mut [u64],
) {
    let slot = (CALLEE >> 2) & (EXECUTION_BRIDGE_SLOTS as u64 - 1);
    let slot_addr = CACHE + slot * size_of::<ExecutionBridge>() as u64;
    let (slot_vpn, slot_host_page) =
        map_m2_readonly_cache_page(fixture, slot_addr & !0xfff, page_table);

    fixture.write(REGISTERS, bridge_regs().as_bytes());
    let mut state = caller.clone();
    state.page_table = page_table.as_ptr() as u64;
    assert_eq!(
        fixture.execute(enter, &mut state),
        Stop::Boundary(ExitKind::ExecutionBridgeCall)
    );
    assert_eq!((state.isa(), state.pc), (Isa::X64, CALLEE));
    state.page_table = page_table.as_ptr() as u64;
    // SAFETY: 夹具已安装信号处置且窗口/page_table 存活。
    assert!(unsafe { Gate::bridge_call(&mut state) }.unwrap());
    assert_eq!(
        (state.isa(), state.pc, state.gpr[0], state.gpr[1]),
        (Isa::A64, TARGET, 11, 31)
    );
    assert_returned_42(fixture, target_exec, &mut state);

    // 清空 M2 别名页槽位：`Gate::bridge_call` 返回 Ok(false)（未命中）且保留 X64 PC。
    fixture.write(
        ALIAS_BACKING + (slot_addr & 0xfff),
        ExecutionBridge::new_zeroed().as_bytes(),
    );
    let mut miss = caller.clone();
    miss.page_table = page_table.as_ptr() as u64;
    fixture.write(REGISTERS, bridge_regs().as_bytes());
    assert_eq!(
        fixture.execute(enter, &mut miss),
        Stop::Boundary(ExitKind::ExecutionBridgeCall)
    );
    miss.page_table = page_table.as_ptr() as u64;
    // SAFETY: 同上。
    assert!(!unsafe { Gate::bridge_call(&mut miss) }.unwrap());
    assert_eq!((miss.isa(), miss.pc), (Isa::X64, CALLEE));

    page_table[slot_vpn] = 0;
    let host_page = fixture.space.host_page_size();
    let rw = (libc::PROT_READ | libc::PROT_WRITE) as u64;
    let shared = (libc::MAP_FIXED | libc::MAP_SHARED) as u64;
    // SAFETY: 同上，恢复主窗口权限供后续测试复用。
    unsafe {
        fixture
            .space
            .map([slot_host_page, host_page, rw, shared, 1, slot_host_page])
    }
    .unwrap();
}

#[test]
fn subpage_bridge_call_handles_uniform_cross_page_and_m2_slow_path() {
    let (mut fixture, enter, target_exec, caller) = setup_bridge_fixture();
    let mut page_table = vec![0u64; CAPACITY >> 12];

    verify_uniform_cross_4k(&mut fixture, &enter, &caller, &page_table);

    let std_view = ExecutionStateView {
        registers: REGISTERS,
        segments: SEGMENTS,
        floating_point: FLOATING,
        flags: 0,
        doorbell: 0,
    };
    fixture.write(VIEW, std_view.as_bytes());
    fixture.publish(Source::new(Isa::X64, CALLEE, vec![0xcc]).unwrap());
    verify_m2_cache_hit_and_miss(&mut fixture, &enter, &target_exec, &caller, &mut page_table);

    // 折叠 INT3 下 A64 栈跨 4 KiB 且低半页为 M2 Mixed：回退 `ExecutionBridgeCall` -> `Gate::bridge_call`。
    fixture.publish_folded_int3();
    let sp_lo_vpn = ((CAPACITY as u64 - 0x2000) >> 12) as usize;
    page_table[sp_lo_vpn] = SubpageTable::make_pte(
        fixture.base(),
        sp_lo_vpn,
        Some(fixture.base() + CAPACITY as u64 - 0x2000),
        PTE_MAPPED | PTE_ALIAS_RESIDENT | PTE_LOGICAL_R | PTE_LOGICAL_W,
    );
    fixture.write(REGISTERS, bridge_regs().as_bytes());
    let mut m2_sp = caller.clone();
    m2_sp.sp = CAPACITY as u64 - 0x1000 + 0x100;
    m2_sp.page_table = page_table.as_ptr() as u64;
    assert_eq!(
        fixture.execute(&enter, &mut m2_sp),
        Stop::Boundary(ExitKind::ExecutionBridgeCall)
    );
    m2_sp.page_table = page_table.as_ptr() as u64;
    // SAFETY: 夹具已安装信号处置且窗口/page_table 存活。
    assert!(unsafe { Gate::bridge_call(&mut m2_sp) }.unwrap());
    assert_eq!((m2_sp.isa(), m2_sp.pc), (Isa::A64, TARGET));
    assert_returned_42(&mut fixture, &target_exec, &mut m2_sp);
}
