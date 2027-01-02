//! x86/x64 硬件 RSB `CALL`/`RET` 返回地址栈（RAS）真机/QEMU 链接执行验证：
//! 直接/间接嵌套调用、`RET imm16`、`call $+5; pop` PIC、>32 深递归回绕、
//! `longjmp`/失配回退、非规范返回地址 `#GP` 及 `Arena::withdraw` SMC 返回垫失效。
use super::*;
use crate::runtime::arena::LinkSite;

struct LinkedFixture {
    memory: crate::runtime::memory::Reservation,
    arena: Arena,
    tables: Arc<JumpTables>,
    owners: Vec<Arc<Executable>>,
    thread: ExecutionThread,
}

impl LinkedFixture {
    fn new() -> Self {
        let tables = Arc::new(JumpTables::new().unwrap());
        Self {
            memory: support::rw_reservation(CAPACITY),
            arena: Arena::linked(4 << 20, Arc::clone(&tables)).unwrap(),
            tables,
            owners: Vec::new(),
            thread: ExecutionThread::new().unwrap(),
        }
    }

    fn admit(&mut self, isa: Isa, pc: u64, bytes: &[u8]) -> Arc<Executable> {
        let artifact = Compiler::compile(Source::new(isa, pc, bytes).unwrap(), target())
            .unwrap_or_else(|e| panic!("{isa:?} compile {pc:#x}: {e}"));
        capture(&artifact);
        let executable = self.arena.publish(&artifact).unwrap();
        self.owners.push(Arc::clone(&executable));
        self.arena
            .admit(isa, pc, executable.native_entry())
            .unwrap();
        executable
    }

    fn execute(&mut self, executable: &Executable, state: &mut Frame) -> Stop {
        let base = self.memory.base();
        // SAFETY: `self.owners` 保持所有已准入产物存活，单线程测试独占 `arena` 与 `tables`。
        unsafe {
            self.thread
                .execute(executable, state, base, Some(&self.tables))
        }
        .unwrap()
    }

    fn write_u64(&mut self, offset: u64, value: u64) {
        let offset = offset as usize;
        assert!(offset <= self.memory.capacity() && 8 <= self.memory.capacity() - offset);
        // SAFETY: 测试独占本窗口且执行已停止，`value` 字节数组独立于 guest 窗口。
        unsafe {
            std::ptr::copy_nonoverlapping(
                value.to_le_bytes().as_ptr(),
                (self.memory.base() as usize + offset) as *mut u8,
                8,
            );
        }
    }

    fn state(&self, isa: Isa, pc: u64, stack: u64) -> Frame {
        let mut state = Frame::new(isa);
        state.pc = pc;
        state.gpr[4] = stack;
        state.flags = 0x202;
        state.window_base = self.memory.base();
        state
    }
}

impl Drop for LinkedFixture {
    fn drop(&mut self) {
        // SAFETY: 测试独占本夹具，全部执行已结束。
        unsafe { self.tables.clear() }.unwrap();
    }
}

fn rel32(from_next: u64, to: u64) -> [u8; 4] {
    (to.wrapping_sub(from_next) as i32).to_le_bytes()
}

#[test]
fn x86_and_x64_ras_chains_direct_indirect_pic_ret_imm16_and_deep_recursion() {
    for isa in [Isa::X86, Isa::X64] {
        let mut fx = LinkedFixture::new();
        let main_pc = 0x2000u64;
        let cont1_pc = main_pc + 5; // after direct call foo
        let foo_pc = 0x3000u64;
        let foo_after_pic = foo_pc + 5; // after call $+5
        let foo_after_ind = foo_after_pic + 4; // pop ebx; sub esp, 8 / push; call eax -> next
        let bar_pc = 0x4000u64;

        // main: call foo (E8 rel32) -> cont1: add eax, 1000; hlt/ud2? 用 Fallthrough（add eax, 1000）停下。
        let mut main_bytes = vec![0xe8];
        main_bytes.extend_from_slice(&rel32(cont1_pc, foo_pc));
        let main_exec = fx.admit(isa, main_pc, &main_bytes);
        let cont1_exec = fx.admit(isa, cont1_pc, &[0x05, 0xe8, 0x03, 0x00, 0x00]); // add eax, 1000

        // foo: call $+5 (PIC, 不污染 RAS!); 块 2: pop ebx; push ecx; call edx (间接 CALL!); 块 3: add eax, 20; ret
        fx.admit(isa, foo_pc, &[0xe8, 0x00, 0x00, 0x00, 0x00]);
        fx.admit(isa, foo_after_pic, &[0x5b, 0x51, 0xff, 0xd2]); // pop ebx; push ecx; call edx
        fx.admit(isa, foo_after_ind, &[0x83, 0xc0, 0x14, 0xc3]); // add eax, 20; ret

        // bar: add eax, 7; ret 4/8（按栈宽弹出压入的 ecx 参数）
        let ret_pop = if isa == Isa::X86 { 4u16 } else { 8u16 };
        let bar_bytes = [0x83, 0xc0, 0x07, 0xc2, ret_pop as u8, 0x00];
        fx.admit(isa, bar_pc, &bar_bytes);

        // 验证 Arena 已把 main 的 Call 槽原地改写为 `BL foo`、把 ret_pad 改写为 `B cont1`。
        let [LinkSite::Call { offset: bl_off, .. }] = fx.arena.exit_slots_for(isa, foo_pc) else {
            panic!("{isa:?}: expected Call LinkSite for foo_pc");
        };
        assert_eq!(
            fx.arena.read_branch_target(*bl_off),
            fx.tables.get(isa, foo_pc)
        );
        let pad_sites = fx.arena.exit_slots_for(isa, cont1_pc);
        assert!(
            !pad_sites.is_empty(),
            "{isa:?}: expected tracked Branch LinkSite for ret_pad cont1_pc"
        );
        for site in pad_sites {
            let LinkSite::Branch {
                offset: pad_off, ..
            } = site
            else {
                panic!("{isa:?}: expected Branch LinkSite for ret_pad cont1_pc: {site:?}");
            };
            assert_eq!(
                fx.arena.read_branch_target(*pad_off),
                cont1_exec.native_entry()
            );
        }

        let mut state = fx.state(isa, main_pc, STACK);
        state.gpr[0] = 1; // eax
        state.gpr[1] = 0x55; // ecx (pushed arg popped by ret imm16)
        state.gpr[2] = bar_pc; // edx (indirect call target)
        assert_eq!(
            fx.execute(&main_exec, &mut state),
            Stop::Boundary(ExitKind::Fallthrough),
            "{isa:?}: entire nested call chain must complete in ONE native entry"
        );
        assert_eq!(state.gpr[0], 1 + 7 + 20 + 1000);
        assert_eq!(state.gpr[3], foo_after_pic); // ebx captured PIC PC via call $+5
        assert_eq!(state.gpr[4], STACK); // ESP/RSP completely balanced
        assert_eq!(state.pc, cont1_pc + 5);
    }

    // 深度 48 递归（超过 32 项环槽容量）：验证环槽模 512 双向回绕与精确累加。
    let mut fx = LinkedFixture::new();
    let rec_pc = 0x5000u64;
    let rec_base_ret = 0x5020u64;
    let rec_after_call = 0x5040u64;
    let done_pc = 0x5080u64;

    // rec(ecx): test ecx, ecx; jz rec_base_ret; add eax, ecx; dec ecx; call rec
    let mut rec_bytes = vec![0x85, 0xc9, 0x0f, 0x84];
    rec_bytes.extend_from_slice(&rel32(rec_pc + 8, rec_base_ret));
    rec_bytes.extend_from_slice(&[0x01, 0xc8, 0x49, 0xe8]);
    let rec_cont_pc = rec_pc + rec_bytes.len() as u64 + 4;
    assert!(rec_cont_pc < rec_base_ret);
    rec_bytes.extend_from_slice(&rel32(rec_cont_pc, rec_pc));
    let _ = rec_after_call;
    let rec_exec = fx.admit(Isa::X86, rec_pc, &rec_bytes);
    fx.admit(Isa::X86, rec_base_ret, &[0xc3]); // ret
    fx.admit(Isa::X86, rec_cont_pc, &[0xc3]); // ret
    fx.admit(Isa::X86, done_pc, &[0x90]); // nop (Fallthrough stop)

    // driver: call rec -> done_pc
    let driver_pc = 0x5060u64;
    let mut driver_bytes = vec![0xe8];
    driver_bytes.extend_from_slice(&rel32(driver_pc + 5, rec_pc));
    let driver_exec = fx.admit(Isa::X86, driver_pc, &driver_bytes);
    // 把 driver 返回点（driver_pc + 5）直接 jmp 到 done_pc，便于一次 native 执行直达终点。
    let mut tramp = vec![0xe9];
    tramp.extend_from_slice(&rel32(driver_pc + 10, done_pc));
    fx.admit(Isa::X86, driver_pc + 5, &tramp);
    let _ = rec_exec;

    let mut state = fx.state(Isa::X86, driver_pc, STACK);
    state.gpr[0] = 0;
    state.gpr[1] = 48; // sum(1..=48) = 1176
    assert_eq!(
        fx.execute(&driver_exec, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(state.gpr[0], 48 * 49 / 2);
    assert_eq!(state.gpr[1], 0);
    assert_eq!(state.gpr[4], STACK);
    assert_eq!(state.pc, done_pc + 1);
}

#[test]
fn x64_and_x86_ras_handles_mismatch_corrupted_noncanonical_ret_and_smc_withdraw() {
    // 1. 失配 RET（push target; ret / longjmp 风格）安全落回 LookupCache，不破坏外层调用方。
    {
        let mut fx = LinkedFixture::new();
        let main_pc = 0x2000u64;
        let main_cont = main_pc + 5;
        let callee_pc = 0x3000u64;
        let detour_pc = 0x3100u64;

        let mut main_bytes = vec![0xe8];
        main_bytes.extend_from_slice(&rel32(main_cont, callee_pc));
        let main_exec = fx.admit(Isa::X86, main_pc, &main_bytes);
        fx.admit(Isa::X86, main_cont, &[0x83, 0xc0, 0x01]); // add eax, 1 (Fallthrough)
        // callee: push imm32(detour_pc); ret（与 RAS 栈顶 main_cont 失配，退回 LookupCache 跳往 detour）
        let mut callee_bytes = vec![0x68];
        callee_bytes.extend_from_slice(&(detour_pc as u32).to_le_bytes());
        callee_bytes.push(0xc3);
        fx.admit(Isa::X86, callee_pc, &callee_bytes);
        // detour: add eax, 40; ret（弹出真返回地址 main_cont，仍命中外层保留的 RAS 槽！）
        fx.admit(Isa::X86, detour_pc, &[0x83, 0xc0, 0x28, 0xc3]);

        let mut state = fx.state(Isa::X86, main_pc, STACK);
        state.gpr[0] = 2;
        assert_eq!(
            fx.execute(&main_exec, &mut state),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(state.gpr[0], 2 + 40 + 1);
        assert_eq!(state.gpr[4], STACK);
    }

    // 2. x64 篡改返回地址（非规范 1<<47 与空槽哨兵值 1<<63 报 #GP；规范 0 与 u64::MAX 退回 Return）：绝不误配 RAS。
    {
        let mut fx = LinkedFixture::new();
        let ret_exec = fx.admit(Isa::X64, 0x6000, &[0xc3]);
        for bad_ret in [1u64 << 47, 1u64 << 63] {
            fx.write_u64(STACK - 8, bad_ret);
            let mut state = fx.state(Isa::X64, 0x6000, STACK - 8);
            let Stop::Fault(fault) = fx.execute(&ret_exec, &mut state) else {
                panic!("noncanonical bad_ret={bad_ret:#x} must fault with SIGSEGV/SI_KERNEL");
            };
            assert_eq!(fault.signal(), libc::SIGSEGV);
            assert_eq!(fault.code(), linux_raw_sys::general::SI_KERNEL as i32);
            assert_eq!(state.exit, ExitKind::X64GeneralProtection.encode(1));
            assert_eq!(state.pc, 0x6000);
            assert_eq!(state.gpr[4], STACK - 8);
        }
        // 规范地址 0 与内核半区 u64::MAX 均不得误配 RAS 空槽（退回未准入 Return 边界）。
        for unmapped_canonical in [0u64, u64::MAX] {
            fx.write_u64(STACK - 8, unmapped_canonical);
            let mut state = fx.state(Isa::X64, 0x6000, STACK - 8);
            assert_eq!(
                fx.execute(&ret_exec, &mut state),
                Stop::Boundary(ExitKind::Return)
            );
            assert_eq!(state.pc, unmapped_canonical);
            assert_eq!(state.gpr[4], STACK);
        }
    }

    // 3. SMC / Arena::withdraw 撤销返回续点：.Lret_pad 立即改回离场桩，替换为新代码后不落旧产物。
    {
        let mut fx = LinkedFixture::new();
        let caller_pc = 0x7000u64;
        let next_pc = caller_pc + 5;
        let target_pc = 0x7100u64;
        let mut caller_bytes = vec![0xe8];
        caller_bytes.extend_from_slice(&rel32(next_pc, target_pc));
        let caller_exec = fx.admit(Isa::X86, caller_pc, &caller_bytes);
        fx.admit(Isa::X86, target_pc, &[0x83, 0xc0, 0x05, 0xc3]); // add eax, 5; ret
        let old_next = fx.admit(Isa::X86, next_pc, &[0x83, 0xc0, 0x0a]); // add eax, 10

        let mut state = fx.state(Isa::X86, caller_pc, STACK);
        state.gpr[0] = 0;
        assert_eq!(
            fx.execute(&caller_exec, &mut state),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(state.gpr[0], 15);

        // 撤下 old_next：验证全部 ret_pad 槽被改回 vacant，且运行停在 next_pc 的 Fallthrough 边界。
        let pad_sites: Vec<(usize, u64)> = fx
            .arena
            .exit_slots_for(Isa::X86, next_pc)
            .iter()
            .map(|site| match *site {
                LinkSite::Branch { offset, vacant } => (offset, vacant),
                other => panic!("expected tracked Branch LinkSite for ret_pad: {other:?}"),
            })
            .collect();
        assert!(!pad_sites.is_empty());
        fx.arena
            .withdraw(Isa::X86, next_pc, old_next.native_entry());
        for &(pad_off, pad_vacant) in &pad_sites {
            assert_eq!(fx.arena.read_branch_target(pad_off), pad_vacant);
        }

        let mut state = fx.state(Isa::X86, caller_pc, STACK);
        state.gpr[0] = 0;
        assert_eq!(
            fx.execute(&caller_exec, &mut state),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(state.pc, next_pc);
        assert_eq!(state.gpr[0], 5);

        // 准入替换版 new_next（add eax, 99）：全部 ret_pad 槽自动改写指向 new_next。
        let new_next = fx.admit(Isa::X86, next_pc, &[0x83, 0xc0, 0x63]);
        for &(pad_off, _) in &pad_sites {
            assert_eq!(
                fx.arena.read_branch_target(pad_off),
                new_next.native_entry()
            );
        }
        let mut state = fx.state(Isa::X86, caller_pc, STACK);
        state.gpr[0] = 0;
        assert_eq!(
            fx.execute(&caller_exec, &mut state),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(state.gpr[0], 5 + 99);
    }
}
