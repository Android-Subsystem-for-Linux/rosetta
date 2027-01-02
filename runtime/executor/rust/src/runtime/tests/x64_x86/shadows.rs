use super::*;
use crate::target::X64TsoMode;

fn x86_code_with(fixture: &mut Fixture, pc: u64, bytes: &[u8], target: Target) -> Arc<Executable> {
    let artifact = Compiler::compile(Source::new(Isa::X86, pc, bytes).unwrap(), target)
        .unwrap_or_else(|e| panic!("Isa::X86 compile {bytes:02x?}: {e}"));
    capture(&artifact);
    fixture.publish(&artifact)
}

fn x86_targets() -> [Target; 2] {
    let base = target();
    [base, base.with_x64_tso(X64TsoMode::ScalarTso)]
}

#[test]
fn x86_displaced_shadow_normal_high_wraparound_and_low_underflow() {
    let mut fixture = Fixture::new(CAPACITY);
    // mov eax, [esi+0x10]; add eax, [esi+0x14]; add eax, [esi+0x18]; mov [esi+0x1c], eax
    let pos_seq: [u8; 12] = [
        0x8b, 0x46, 0x10, 0x03, 0x46, 0x14, 0x03, 0x46, 0x18, 0x89, 0x46, 0x1c,
    ];
    // mov eax, [esi-0x10]; add eax, [esi-0x0c]; add eax, [esi-0x08]; mov [esi-0x04], eax
    let neg_seq: [u8; 12] = [
        0x8b, 0x46, 0xf0, 0x03, 0x46, 0xf4, 0x03, 0x46, 0xf8, 0x89, 0x46, 0xfc,
    ];

    for t in x86_targets() {
        let pos_code = x86_code_with(&mut fixture, PC, &pos_seq, t);
        // 1. 常规区间（esi = 0x4000 >= 4096）：走受守卫影子热路径。
        write_u32(&mut fixture, 0x4010, 100);
        write_u32(&mut fixture, 0x4014, 200);
        write_u32(&mut fixture, 0x4018, 300);
        write_u32(&mut fixture, 0x401c, 0);
        let mut state = x86_state(&fixture, PC, STACK);
        state.gpr[6] = 0x4000;
        assert_eq!(
            fixture.execute(&pos_code, &mut state),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(state.gpr[0], 600);
        assert_eq!(read_u32(&fixture, 0x401c), 600);

        // 2. 高端 32 位回绕（esi = 0xffff_fff8 -> +0x10..+0x1c 回绕到 0x0008..0x0014）：守卫命中走慢路径。
        write_u32(&mut fixture, 0x0008, 11);
        write_u32(&mut fixture, 0x000c, 22);
        write_u32(&mut fixture, 0x0010, 33);
        write_u32(&mut fixture, 0x0014, 0);
        let mut state = x86_state(&fixture, PC, STACK);
        state.gpr[6] = 0xffff_fff8;
        assert_eq!(
            fixture.execute(&pos_code, &mut state),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(state.gpr[0], 66);
        assert_eq!(read_u32(&fixture, 0x0014), 66);

        // 3. 负位移常规与低端边界（esi = 0x0020 < 4096 走慢路径；esi = 0x0004 回绕至 0xffff_fff4 精准 SIGSEGV）。
        let neg_code = x86_code_with(&mut fixture, PC, &neg_seq, t);
        write_u32(&mut fixture, 0x4030, 7);
        write_u32(&mut fixture, 0x4034, 8);
        write_u32(&mut fixture, 0x4038, 9);
        write_u32(&mut fixture, 0x403c, 0);
        let mut state = x86_state(&fixture, PC, STACK);
        state.gpr[6] = 0x4040;
        assert_eq!(
            fixture.execute(&neg_code, &mut state),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(read_u32(&fixture, 0x403c), 24);

        write_u32(&mut fixture, 0x0010, 3);
        write_u32(&mut fixture, 0x0014, 4);
        write_u32(&mut fixture, 0x0018, 5);
        write_u32(&mut fixture, 0x001c, 0);
        let mut state = x86_state(&fixture, PC, STACK);
        state.gpr[6] = 0x0020;
        assert_eq!(
            fixture.execute(&neg_code, &mut state),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(read_u32(&fixture, 0x001c), 12);

        let mut state = x86_state(&fixture, PC, STACK);
        state.gpr[6] = 0x0004;
        let Stop::Fault(fault) = fixture.execute(&neg_code, &mut state) else {
            panic!("underflow [0x4 - 0x10] must SIGSEGV at wrapped 0xffff_fff4");
        };
        assert_eq!(fault.signal(), libc::SIGSEGV);
        assert_eq!(fault.address(), 0xffff_fff4);
        assert_eq!(state.pc, PC);
        assert_eq!(state.gpr[6], 0x0004);
    }
}

#[test]
fn x86_loop_hoisted_shadow_self_overwrite_fault_x87_butterfly_and_32bit_lea() {
    let mut fixture = Fixture::new(CAPACITY);
    // 1. 循环提升受守卫影子：nop; add eax, [esi+0x10]; add eax, [esi+0x14]; sub ecx, 1; jne loop
    let loop_bytes: [u8; 12] = [
        0x90, 0x03, 0x46, 0x10, 0x03, 0x46, 0x14, 0x83, 0xe9, 0x01, 0x75, 0xf5,
    ];
    // 2. 自覆盖访存（x64_rebuilt_base 走 Location::GuestAddress(29)）：前 4 次读末页合法偏移
    //    满足 Relaxed/ScalarTso 受守卫影子阈值，第 5 条 `mov eax, [eax+0x14]` 落入上端 PROT_NONE 保护页。
    let self_ov: [u8; 15] = [
        0x8b, 0x50, 0x04, // mov edx, [eax+4]
        0x03, 0x50, 0x08, // add edx, [eax+8]
        0x03, 0x50, 0x0c, // add edx, [eax+12]
        0x8b, 0x48, 0x04, // mov ecx, [eax+4]
        0x8b, 0x40, 0x14, // mov eax, [eax+0x14] -> faults at CAPACITY + 4
    ];
    // 3. x87 缓存段 + 受守卫影子：fld [esi+0x10]; fmul [esi+0x14]; fadd [esi+0x18]; fstp [esi+0x1c]
    let x87_bytes: [u8; 12] = [
        0xd9, 0x46, 0x10, 0xd8, 0x4e, 0x14, 0xd8, 0x46, 0x18, 0xd9, 0x5e, 0x1c,
    ];
    // 4. 32 位直发 LEA 回绕并清零高 32 位：lea eax, [esi+0x10]; lea edx, [esi+ecx*4+0x10]
    let lea_bytes: [u8; 7] = [0x8d, 0x46, 0x10, 0x8d, 0x54, 0x8e, 0x10];

    for t in x86_targets() {
        let loop_code = x86_code_with(&mut fixture, PC, &loop_bytes, t);
        write_u32(&mut fixture, 0x4010, 5);
        write_u32(&mut fixture, 0x4014, 7);
        let mut state = x86_state(&fixture, PC, STACK);
        state.gpr[0] = 0;
        state.gpr[1] = 4;
        state.gpr[6] = 0x4000;
        assert_eq!(
            fixture.execute(&loop_code, &mut state),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(state.gpr[0], 48);

        write_u32(&mut fixture, 0x0008, 10);
        write_u32(&mut fixture, 0x000c, 15);
        let mut state = x86_state(&fixture, PC, STACK);
        state.gpr[0] = 0;
        state.gpr[1] = 3;
        state.gpr[6] = 0xffff_fff8;
        assert_eq!(
            fixture.execute(&loop_code, &mut state),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(state.gpr[0], 75);

        // 自覆盖故障恢复原 EAX（非零位移热路径）。
        let self_code = x86_code_with(&mut fixture, PC, &self_ov, t);
        let base_eax = CAPACITY as u64 - 0x10;
        write_u32(&mut fixture, base_eax + 4, 10);
        write_u32(&mut fixture, base_eax + 8, 20);
        write_u32(&mut fixture, base_eax + 12, 30);
        let mut state = x86_state(&fixture, PC, STACK);
        state.gpr[0] = base_eax;
        let Stop::Fault(fault) = fixture.execute(&self_code, &mut state) else {
            panic!("unmapped self-overwrite load must SIGSEGV");
        };
        assert_eq!(fault.signal(), libc::SIGSEGV);
        assert_eq!(fault.address(), CAPACITY as u64 + 4);
        assert_eq!(state.pc, PC + 12);
        assert_eq!(state.gpr[0], base_eax);
        assert_eq!(state.gpr[1], 10);
        assert_eq!(state.gpr[2], 60);

        // x87 缓存段正常 + 32 位回绕。
        let x87_code = x86_code_with(&mut fixture, PC, &x87_bytes, t);
        for (base, off) in [(0x4000u64, 0x4010u64), (0xffff_fff8, 0x0008)] {
            write_u32(&mut fixture, off, 2.5f32.to_bits());
            write_u32(&mut fixture, off + 4, 4.0f32.to_bits());
            write_u32(&mut fixture, off + 8, 1.25f32.to_bits());
            write_u32(&mut fixture, off + 12, 0);
            let mut state = x86_state(&fixture, PC, STACK);
            state.gpr[6] = base;
            assert_eq!(
                fixture.execute(&x87_code, &mut state),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_eq!(f32::from_bits(read_u32(&fixture, off + 12)), 11.25f32);
        }

        // 32 位直发 LEA 回绕。
        let lea_code = x86_code_with(&mut fixture, PC, &lea_bytes, t);
        let mut state = x86_state(&fixture, PC, STACK);
        state.gpr[6] = 0xffff_fff8;
        state.gpr[1] = 0x10;
        assert_eq!(
            fixture.execute(&lea_code, &mut state),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(state.gpr[0], 0x0000_0008);
        assert_eq!(state.gpr[2], 0x0000_0048);
    }
}
