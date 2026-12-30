use super::*;
use crate::runtime::memory::Reservation;

#[test]
fn register_immediate_memory_and_leave_follow_independent_stack_transitions() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut count = 0;
    for case in Case::all() {
        let code = compile(&mut fixture, &case, false);
        let sign = 1u64 << (case.width * 8 - 1);
        for (value, flags) in [
            (0, 0x202),
            (1, 0x246),
            (sign, 0xa96),
            (u64::MAX, 0xed7),
            (DATA, 0x602),
        ] {
            let (mut before, mut memory) = prepare(&mut fixture, &case, value);
            before.flags = flags;
            if let Effect::Push(Input::Register(register)) = case.effect
                && register != 4
            {
                before.gpr[register as usize] = value;
            }
            case.prepare(&before, &mut memory, value);
            fixture.write_bytes(0, &memory);
            let (expected, expected_memory) = case.expected(&before, &memory);
            let mut state = before;
            assert_eq!(
                fixture.execute(&code, &mut state),
                Stop::Boundary(ExitKind::Fallthrough),
                "{}",
                case.name
            );
            assert_eq!(state, expected, "{} value={value:#x}", case.name);
            assert_eq!(
                fixture.bytes(),
                expected_memory,
                "{} value={value:#x}",
                case.name
            );
            count += 1;
        }
    }
    eprintln!("x64 stack ordinary values: {count} full Frame/memory cases");
}

#[test]
fn stack_instructions_preserve_an_actual_preceding_deferred_flags_record() {
    let mut fixture = Fixture::new(CAPACITY);
    for width in [2, 8] {
        let cases = [
            Case::push_register(width, 0),
            Case::push_memory(width),
            Case::pop_register(width, 5),
            Case::pop_memory(width),
            Case::leave(width),
        ];
        for case in cases {
            let prefix = [0x00, 0xd8]; // ADD AL,BL: 0xff+1 sets CF/PF/AF/ZF.
            let mut bytes = prefix.to_vec();
            bytes.extend(&case.bytes);
            let code = fixture.code(PC, &bytes);
            let (mut input, memory) = prepare(&mut fixture, &case, DATA);
            input.flags = 0x202;
            input.gpr[0] = 0x1234_5678_abcd_00ff;
            input.gpr[3] = 1;
            let mut at_stack = input.clone();
            at_stack.gpr[0] = 0x1234_5678_abcd_0000;
            at_stack.flags = 0x257;
            let (mut expected, expected_memory) = case.expected(&at_stack, &memory);
            expected.pc += prefix.len() as u64;
            assert_eq!(
                fixture.execute(&code, &mut input),
                Stop::Boundary(ExitKind::Fallthrough),
                "{}",
                case.name
            );
            assert_eq!(input, expected, "{} deferred flags", case.name);
            assert_eq!(fixture.bytes(), expected_memory);
        }
    }
}

#[test]
fn nested_real_function_frames_use_push_pop_leave_and_call_return() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut main = vec![0x55, 0x48, 0x89, 0xe5, 0xe8];
    main.extend((0x2000i32 - (PC as i32 + 9)).to_le_bytes());
    let first = fixture.code(PC, &main);
    let callee = fixture.code(
        0x2000,
        &[
            0x55, 0x48, 0x89, 0xe5, 0x50, 0xb8, 42, 0, 0, 0, 0x5b, 0xc9, 0xc3,
        ],
    );
    let continuation = fixture.code(PC + 9, &[0xc9, 0xc3]);
    let end = fixture.code(0x3000, &[0x90]);
    let mut state = fixture.state(PC, STACK);
    state.gpr[0] = DATA;
    fixture.write(STACK, 0x3000);
    let mut expected = state.clone();
    let mut memory = fixture.bytes();
    for (slot, value) in [
        (STACK - 8, state.gpr[5]),
        (STACK - 16, PC + 9),
        (STACK - 24, STACK - 8),
        (STACK - 32, DATA),
    ] {
        memory[slot as usize..slot as usize + 8].copy_from_slice(&value.to_le_bytes());
    }
    assert_eq!(
        fixture.execute(&first, &mut state),
        Stop::Boundary(ExitKind::Call)
    );
    assert_eq!(state.pc, 0x2000);
    assert_eq!(
        fixture.execute(&callee, &mut state),
        Stop::Boundary(ExitKind::Return)
    );
    assert_eq!(state.pc, PC + 9);
    assert_eq!(
        fixture.execute(&continuation, &mut state),
        Stop::Boundary(ExitKind::Return)
    );
    assert_eq!(state.pc, 0x3000);
    assert_eq!(
        fixture.execute(&end, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    expected.gpr[0] = 42;
    expected.gpr[3] = DATA;
    expected.gpr[4] = STACK + 8;
    expected.pc = 0x3001;
    assert_eq!(state, expected);
    assert_eq!(fixture.bytes(), memory);
}

#[test]
fn leave_uses_full_rbp_above_four_gibibytes_even_with_address_override() {
    let high = 1usize << 32;
    let mut memory = Reservation::new(high + 65536).unwrap();
    let page = memory.page_size();
    memory
        .protect(0, page, libc::PROT_READ | libc::PROT_WRITE)
        .unwrap();
    memory
        .protect(high, page, libc::PROT_READ | libc::PROT_WRITE)
        .unwrap();
    let mut thread = ExecutionThread::new().unwrap();
    let mut arena = Arena::new(65536).unwrap();
    for (bytes, width) in [
        (vec![0x66, 0xc9], 2),
        (vec![0x67, 0x66, 0xc9], 2),
        (vec![0x67, 0xc9], 8),
    ] {
        let code = arena
            .publish(&Fixture::artifact(PC, &bytes, target()))
            .unwrap();
        // SAFETY: Only these two owned pages are writable; neither aliases Rust objects.
        unsafe {
            ((memory.base() + 32) as *mut u64).write(0x1111);
            ((memory.base() + high as u64 + 32) as *mut u64).write(DATA);
        }
        let mut state = frame(Isa::X64);
        state.pc = PC;
        state.gpr[4] = STACK;
        state.gpr[5] = high as u64 + 32;
        state.flags = 0xed7;
        let mut expected = state.clone();
        expected.window_base = memory.base();
        expected.pc = PC + bytes.len() as u64;
        expected.gpr[4] = high as u64 + 32 + width;
        expected.gpr[5] = if width == 2 {
            high as u64 | (DATA & 0xffff)
        } else {
            DATA
        };
        // SAFETY: The complete logical window is reserved, its full-RBP source is readable,
        // and this finite x64 snippet never touches the inaccessible old stack pointer.
        assert_eq!(
            unsafe { thread.run(&code, &mut state, memory.base()) }.unwrap(),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(state, expected);
        // SAFETY: Both explicitly mapped data cells remain readable after the load-only instruction.
        unsafe {
            assert_eq!(((memory.base() + 32) as *const u64).read(), 0x1111);
            assert_eq!(
                ((memory.base() + high as u64 + 32) as *const u64).read(),
                DATA
            );
        }
    }
}

#[test]
fn sysv_general_dynamic_tls_call_and_rex_w_prefixed_ret_execute_in_64bit_mode() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut state = fixture.state(PC, STACK);
    // 16 字节标准 SysV AMD64 GD TLS 序列：
    //   66 48 8d 3d 40 00 00 00   data16 lea rdi, [rip + 0x40]  (len=8, next=PC+8)
    //   66 66 48 e8 20 00 00 00   data16 data16 rex.W call +0x20 (len=8, target=PC+0x30)
    let tls_call = [
        0x66, 0x48, 0x8d, 0x3d, 0x40, 0x00, 0x00, 0x00, // lea rdi, [rip + 0x40]
        0x66, 0x66, 0x48, 0xe8, 0x20, 0x00, 0x00, 0x00, // call PC + 0x30
    ];
    let code = fixture.code(PC, &tls_call);
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::Call)
    );
    assert_eq!(state.gpr[7], PC + 8 + 0x40, "66 48 LEA must use 64-bit RDI");
    assert_eq!(
        state.gpr[4],
        STACK - 8,
        "66 66 48 CALL must push 8-byte RIP"
    );
    assert_eq!(
        state.pc,
        PC + 16 + 0x20,
        "66 66 48 CALL target must use rel32"
    );
    assert_eq!(fixture.read(STACK - 8), PC + 16);

    // 被调方用 `66 48 c3`（data16 rex.W ret）返回，须弹出 8 字节恢复到 PC + 16。
    let ret_code = fixture.code(state.pc, &[0x66, 0x48, 0xc3]);
    assert_eq!(
        fixture.execute(&ret_code, &mut state),
        Stop::Boundary(ExitKind::Return)
    );
    assert_eq!(state.pc, PC + 16);
    assert_eq!(state.gpr[4], STACK);
}
