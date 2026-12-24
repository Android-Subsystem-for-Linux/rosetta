//! 32 位 x86（`Isa::X86`）AArch64 真执行验证：32 位段回绕、16 位寻址与串操作、4 字节栈、
//! LOOP/PUSHAD/POPAD/ENTER/XLAT/BCD/ARPL、段选择子、扩展 x87/FNSAVE/超越函数与边界恢复。
use super::x64_fixture::Fixture;
use super::*;

const PC: u64 = 0x2000;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 65536;

fn x86_code(fixture: &mut Fixture, pc: u64, bytes: &[u8]) -> Arc<Executable> {
    let artifact = Compiler::compile(Source::new(Isa::X86, pc, bytes).unwrap(), target())
        .unwrap_or_else(|e| panic!("Isa::X86 compile {bytes:02x?}: {e}"));
    capture(&artifact);
    fixture.publish(&artifact)
}

fn run_fallthrough(fixture: &mut Fixture, bytes: &[u8], state: &mut Frame) {
    let code = x86_code(fixture, state.pc, bytes);
    assert_eq!(
        fixture.execute(&code, state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
}

fn x86_state(fixture: &Fixture, pc: u64, stack: u64) -> Frame {
    let mut state = Frame::new(Isa::X86);
    for i in 0..8 {
        state.gpr[i] = (i as u64 + 1) * 0x1111_0001;
    }
    for i in 8..16 {
        state.gpr[i] = 0xdead_beef_0000_0000 | (i as u64);
    }
    state.q = core::array::from_fn(|v| core::array::from_fn(|b| (v * 11 + b + 1) as u8));
    state.pc = pc;
    state.gpr[4] = stack;
    state.flags = 0x202;
    state.window_base = fixture.memory.base();
    state
}

fn read_u32(fixture: &Fixture, offset: u64) -> u32 {
    fixture.read(offset) as u32
}

fn write_u32(fixture: &mut Fixture, offset: u64, value: u32) {
    fixture.write_bytes(offset as usize, &value.to_le_bytes());
}

fn ext80_from_f64(value: f64) -> [u8; 16] {
    let (v, _) = crate::helpers::x87_convert::from_f64_bits(value.to_bits());
    let mut slot = [0u8; 16];
    slot[..8].copy_from_slice(&v.sig.to_le_bytes());
    slot[8..10].copy_from_slice(&v.exp.to_le_bytes());
    slot
}

fn f64_from_ext80(slot: &[u8; 16]) -> f64 {
    let v = crate::helpers::x87::Ext80 {
        sig: u64::from_le_bytes(slot[..8].try_into().unwrap()),
        exp: u16::from_le_bytes([slot[8], slot[9]]),
    };
    f64::from_bits(crate::helpers::x87_convert::to_narrow(v, false, 0).0)
}

fn push_st0(state: &mut Frame, value: f64) {
    let top = (((state.x87_status >> 27) & 7) as usize + 7) & 7;
    let (v, _) = crate::helpers::x87_convert::from_f64_bits(value.to_bits());
    state.x87[top] = ext80_from_f64(value);
    let shift = 32 + top * 2;
    state.x87_status = (state.x87_status & !(0x3800_0000 | (3u64 << shift)))
        | ((top as u64) << 27)
        | (v.tag() << shift);
}

fn st_f64(state: &Frame, logical: usize) -> f64 {
    let top = ((state.x87_status >> 27) & 7) as usize;
    f64_from_ext80(&state.x87[(top + logical) & 7])
}

#[test]
fn x86_segment_32bit_wraparound_mov_and_bit_test() {
    let mut fixture = Fixture::new(CAPACITY);
    write_u32(&mut fixture, 0x4000, 0x1234_5678);
    write_u32(&mut fixture, 0x0080, 0x0000_0005);

    let mut state = x86_state(&fixture, PC, STACK);
    state.tls[crate::ir::Tls::Gs as usize] = 0x4004;
    run_fallthrough(
        &mut fixture,
        &[0x65, 0x8b, 0x05, 0xfc, 0xff, 0xff, 0xff],
        &mut state,
    );
    assert_eq!(state.gpr[0], 0x1234_5678);

    // mov edx, gs:[ecx]; bts gs:[ecx], ebx (bit 3 -> 0x0d, old CF=0)
    let mut state = x86_state(&fixture, PC, STACK);
    state.tls[crate::ir::Tls::Gs as usize] = 0x0100;
    state.gpr[1] = 0xffff_ff80;
    state.gpr[3] = 3;
    run_fallthrough(
        &mut fixture,
        &[0x65, 0x8b, 0x11, 0x65, 0x0f, 0xab, 0x19],
        &mut state,
    );
    state.materialize_flags().unwrap();
    assert_eq!(state.gpr[2], 5);
    assert_eq!(read_u32(&fixture, 0x0080), 0x0d);
    assert_eq!(state.flags & 1, 0);
}

#[test]
fn x86_16bit_addressing_and_rep_string_preserve_high_16_bits() {
    let mut fixture = Fixture::new(CAPACITY);
    write_u32(&mut fixture, 0x0004, 0xCAFE_BABE);
    // 0x67 mov eax, [bx + si + 4] with bx=0xfff0, si=0x0010 -> (0xfff0 + 0x10 + 4) & 0xffff = 4
    let mut state = x86_state(&fixture, PC, STACK);
    state.gpr[3] = 0x1234_fff0;
    state.gpr[6] = 0x5678_0010;
    run_fallthrough(&mut fixture, &[0x67, 0x8b, 0x40, 0x04], &mut state);
    assert_eq!(state.gpr[0], 0xCAFE_BABE);

    // 0x67 rep movsb: preserves upper 16 bits of ECX, ESI, EDI
    fixture.write_bytes(0x3000, b"ABCD");
    fixture.write_bytes(0x3100, b"zzzz");
    let mut state = x86_state(&fixture, PC, STACK);
    state.gpr[1] = 0xAAAA_0004;
    state.gpr[6] = 0xBBBB_3000;
    state.gpr[7] = 0xCCCC_3100;
    run_fallthrough(&mut fixture, &[0x67, 0xf3, 0xa4], &mut state);
    assert_eq!(&fixture.bytes()[0x3100..0x3104], b"ABCD");
    assert_eq!(state.gpr[1], 0xAAAA_0000);
    assert_eq!(state.gpr[6], 0xBBBB_3004);
    assert_eq!(state.gpr[7], 0xCCCC_3104);
}

#[test]
fn x86_4byte_stack_call_ret_pushad_popad_enter_leave() {
    let mut fixture = Fixture::new(CAPACITY);

    // call +0x10 -> pushes 4-byte PC+5 at STACK-4
    let code = x86_code(&mut fixture, PC, &[0xe8, 0x10, 0, 0, 0]);
    let mut state = x86_state(&fixture, PC, STACK);
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::Call)
    );
    assert_eq!(state.pc, PC + 5 + 0x10);
    assert_eq!(state.gpr[4], STACK - 4);
    assert_eq!(read_u32(&fixture, STACK - 4), (PC + 5) as u32);

    // ret 8 -> pops 4-byte return PC and adds 4+8=12 to ESP
    let code = x86_code(&mut fixture, PC, &[0xc2, 0x08, 0x00]);
    let mut state = x86_state(&fixture, PC, STACK - 4);
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::Return)
    );
    assert_eq!(state.pc, PC + 5);
    assert_eq!(state.gpr[4], STACK + 8);

    // pushad; xor eax, eax; xor edi, edi; popad -> restores all 7 regs and ESP
    let before = x86_state(&fixture, PC, STACK);
    let mut state = before.clone();
    run_fallthrough(
        &mut fixture,
        &[0x60, 0x31, 0xc0, 0x31, 0xff, 0x61],
        &mut state,
    );
    assert_eq!(state.gpr[..8], before.gpr[..8]);
    assert_eq!(read_u32(&fixture, STACK - 20), STACK as u32); // old ESP slot (slot 3 = STACK - 32 + 12)

    // pusha; popa -> preserves upper 16 bits of EAX..EDI
    let before = x86_state(&fixture, PC, STACK);
    let mut state = before.clone();
    run_fallthrough(&mut fixture, &[0x66, 0x60, 0x66, 0x61], &mut state);
    assert_eq!(state.gpr[..8], before.gpr[..8]);

    // enter 16, 2; leave -> verifies display copy & frame teardown
    write_u32(&mut fixture, 0x7000 - 4, 0x1122_3344); // display[0] at [old_EBP - 4]
    let mut state = x86_state(&fixture, PC, STACK);
    state.gpr[5] = 0x7000;
    run_fallthrough(&mut fixture, &[0xc8, 0x10, 0x00, 0x02], &mut state);
    assert_eq!(state.gpr[5], STACK - 4);
    assert_eq!(state.gpr[4], STACK - 12 - 16);
    assert_eq!(read_u32(&fixture, STACK - 4), 0x7000);
    assert_eq!(read_u32(&fixture, STACK - 8), 0x1122_3344);
    assert_eq!(read_u32(&fixture, STACK - 12), (STACK - 4) as u32);

    run_fallthrough(&mut fixture, &[0xc9], &mut state);
    assert_eq!(state.gpr[5], 0x7000);
    assert_eq!(state.gpr[4], STACK);

    // 16-bit pop sp zero-extends high 32 bits of ESP in Isa::X86
    fixture.write_bytes((STACK - 2) as usize, &0x1234u16.to_le_bytes());
    let mut state = x86_state(&fixture, PC, STACK - 2);
    run_fallthrough(&mut fixture, &[0x66, 0x5c], &mut state);
    assert_eq!(state.gpr[4], (STACK & 0xffff_0000) | 0x1234);
}

#[test]
fn x86_loop_jcxz_xlat_flags_bcd_and_arpl() {
    let mut fixture = Fixture::new(CAPACITY);

    // inc eax; loop -3 (ECX=5 -> EAX+=5, ECX=0)
    let code = x86_code(&mut fixture, PC, &[0x40, 0xe2, 0xfd]);
    let mut state = x86_state(&fixture, PC, STACK);
    state.gpr[0] = 10;
    state.gpr[1] = 5;
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(state.gpr[0], 15);
    assert_eq!(state.gpr[1], 0);

    // jcxz +4 with ECX=0x1_0000 -> CX==0 so branch taken!
    let code = x86_code(&mut fixture, PC, &[0x67, 0xe3, 0x04]);
    let mut state = x86_state(&fixture, PC, STACK);
    state.gpr[1] = 0x0001_0000;
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::Jump)
    );
    assert_eq!(state.pc, PC + 3 + 4);

    // xlatb with gs: wraparound
    fixture.write_bytes(0x0045, &[0x9a]);
    let code = x86_code(&mut fixture, PC, &[0x65, 0xd7]);
    let mut state = x86_state(&fixture, PC, STACK);
    state.tls[crate::ir::Tls::Gs as usize] = 0x0100;
    state.gpr[3] = 0xffff_ff40;
    state.gpr[0] = 0x1234_5605;
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(state.gpr[0], 0x1234_569a);

    // stc; cmc; lahf; sahf after deferred SUB
    let code = x86_code(&mut fixture, PC, &[0x29, 0xd8, 0xf9, 0x9f, 0xf5, 0x9e]);
    let mut state = x86_state(&fixture, PC, STACK);
    state.gpr[0] = 10;
    state.gpr[3] = 10; // sub eax, ebx -> ZF=1, CF=0 -> stc -> CF=1 -> lahf saves ZF=1,CF=1 -> cmc -> CF=0 -> sahf restores CF=1
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    state.materialize_flags().unwrap();
    assert_eq!(state.flags & 0x41, 0x41);

    // BCD: DAA (0x15 + 0x27 = 0x3c -> 0x42), AAM 10 (57 -> AH=5, AL=7), AAD 10 (-> AL=57, AH=0), SALC
    let code = x86_code(&mut fixture, PC, &[0x27]);
    let mut state = x86_state(&fixture, PC, STACK);
    state.gpr[0] = 0x3c;
    state.flags = 0x202;
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(state.gpr[0] & 0xff, 0x42);

    let code = x86_code(&mut fixture, PC, &[0xd4, 10, 0xd5, 10, 0xf9, 0xd6]);
    let mut state = x86_state(&fixture, PC, STACK);
    state.gpr[0] = 57;
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(state.gpr[0] & 0xffff, 0x00ff); // AAM->0x0507, AAD->0x0039, STC+SALC->AL=0xff

    // AAM 0 -> #DE (ExecutionThread maps X64DivideError to Stop::Fault(SIGFPE, FPE_INTDIV))
    let code = x86_code(&mut fixture, PC, &[0xd4, 0]);
    let mut state = x86_state(&fixture, PC, STACK);
    let Stop::Fault(fault) = fixture.execute(&code, &mut state) else {
        panic!("AAM 0 must fault with SIGFPE");
    };
    assert_eq!(fault.signal(), libc::SIGFPE);
    assert_eq!(fault.code(), linux_raw_sys::general::FPE_INTDIV as i32);
    assert_eq!(state.exit, ExitKind::X64DivideError.encode(2));

    // ARPL reg & mem: adjust (RPL 1 < 3 -> ZF=1, RPL=3) & no-adjust (RPL 3 >= 2 -> ZF=0), preserving CF=1
    let code = x86_code(&mut fixture, PC, &[0xf9, 0x63, 0xd8]); // stc; arpl ax, bx
    let mut state = x86_state(&fixture, PC, STACK);
    state.gpr[0] = 0x1234_0011;
    state.gpr[3] = 0x0003;
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    state.materialize_flags().unwrap();
    assert_eq!(state.gpr[0], 0x1234_0013);
    assert_eq!(state.flags & 0x41, 0x41); // ZF=1, CF=1 preserved

    fixture.write_bytes(0x4000, &0x0023u16.to_le_bytes());
    let code = x86_code(&mut fixture, PC, &[0xf9, 0x63, 0x19]); // stc; arpl [ecx], bx
    let mut state = x86_state(&fixture, PC, STACK);
    state.gpr[1] = 0x4000;
    state.gpr[3] = 0x0002; // 3 >= 2 -> no adjust, ZF=0, CF=1 preserved
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    state.materialize_flags().unwrap();
    assert_eq!(fixture.read(0x4000) as u16, 0x0023);
    assert_eq!(state.flags & 0x41, 0x01);
}

#[test]
fn x86_segments_and_cpuid_contract() {
    let mut fixture = Fixture::new(CAPACITY);

    // mov eax, gs; push fs; mov gs, bx
    let code = x86_code(&mut fixture, PC, &[0x8c, 0xe8, 0x0f, 0xa0, 0x8e, 0xeb]);
    let mut state = x86_state(&fixture, PC, STACK);
    state.seg_selectors[asl_abi_shim::EXECUTION_SEG_FS as usize] = 0x0033;
    state.seg_selectors[asl_abi_shim::EXECUTION_SEG_GS as usize] = 0x0063;
    state.gpr[3] = 0x1234_0073;
    let stop = fixture.execute(&code, &mut state);
    assert_eq!(
        stop,
        Stop::Boundary(ExitKind::X86SegmentLoad {
            segment: asl_abi_shim::EXECUTION_SEG_GS,
            selector: 0x0073,
        })
    );
    assert_eq!(state.gpr[0], 0x0063);
    assert_eq!(state.gpr[4], STACK - 4);
    assert_eq!(read_u32(&fixture, STACK - 4), 0x0033);
    assert_eq!(
        state.seg_selectors[asl_abi_shim::EXECUTION_SEG_GS as usize],
        0x0073
    );

    // pop fs
    write_u32(&mut fixture, STACK - 4, 0x005b);
    let code = x86_code(&mut fixture, PC, &[0x0f, 0xa1]);
    let mut state = x86_state(&fixture, PC, STACK - 4);
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::X86SegmentLoad {
            segment: asl_abi_shim::EXECUTION_SEG_FS,
            selector: 0x005b,
        })
    );
    assert_eq!(state.gpr[4], STACK);
    assert_eq!(
        state.seg_selectors[asl_abi_shim::EXECUTION_SEG_FS as usize],
        0x005b
    );

    // CPUID leaf 1 (no SEP bit 11), 0x80000001 (no SYSCALL/LM), 0x80000008 (32/32)
    let code = x86_code(&mut fixture, PC, &[0x0f, 0xa2]);
    let mut state = x86_state(&fixture, PC, STACK);
    state.gpr[0] = 1;
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(state.gpr[2] & (1 << 11), 0); // SEP cleared

    let mut state = x86_state(&fixture, PC, STACK);
    state.gpr[0] = 0x8000_0001;
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(state.gpr[2] & ((1 << 11) | (1 << 29)), 0);

    let mut state = x86_state(&fixture, PC, STACK);
    state.gpr[0] = 0x8000_0008;
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(state.gpr[0], 0x2020);
}

#[test]
fn x86_x87_extended_ops_fnsave_frstor_and_transcendentals() {
    let mut fixture = Fixture::new(CAPACITY);

    // FIST (non-popping) + FXAM + FCMOVB (taken/untaken) + FNCLEX + FFREE + FINCSTP/FDECSTP
    let code = x86_code(
        &mut fixture,
        PC,
        &[
            0xdb, 0x13, // fist dword [ebx] (non-popping!)
            0xd9, 0xe5, // fxam
            0xf9, // stc (CF=1)
            0xda, 0xc1, // fcmovb st(0), st(1) -> taken!
            0xf8, // clc (CF=0)
            0xda, 0xc2, // fcmovb st(0), st(2) -> not taken!
            0xdb, 0xe2, // fnclex
            0xdd, 0xc2, // ffree st(2)
        ],
    );
    let mut state = x86_state(&fixture, PC, STACK);
    state.gpr[3] = 0x4000;
    push_st0(&mut state, 99.0);
    push_st0(&mut state, 42.0);
    push_st0(&mut state, -7.0);
    state.x87_status |= 0x003f << 16; // sticky exceptions set
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(read_u32(&fixture, 0x4000) as i32, -7);
    assert_eq!(st_f64(&state, 0), 42.0); // moved from ST(1), NOT overwritten by ST(2)
    assert_eq!((state.x87_status >> 16) & 0x80ff, 0); // FNCLEX cleared exceptions
    let st2_phys = (((state.x87_status >> 27) & 7) as usize + 2) & 7;
    assert_eq!((state.x87_status >> (32 + st2_phys * 2)) & 3, 3); // FFREE ST(2) -> TAG_EMPTY

    // FNSAVE (108 B) re-inits FPU, then FRSTOR restores exact stack & TOP!
    let save_restore = x86_code(&mut fixture, PC, &[0xdd, 0x33]); // fnsave [ebx]
    let restore = x86_code(&mut fixture, PC + 2, &[0xdd, 0x23]); // frstor [ebx]
    let mut state = x86_state(&fixture, PC, STACK);
    state.gpr[3] = 0x4100;
    push_st0(&mut state, 3.25);
    push_st0(&mut state, -1.5);
    let before_status = state.x87_status;
    assert_eq!(
        fixture.execute(&save_restore, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(state.x87_status, 0x037f | (0xffffu64 << 32)); // re-initialized
    assert_eq!(
        fixture.execute(&restore, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(state.x87_status, before_status);
    assert!((st_f64(&state, 0) - (-1.5)).abs() < 1e-12);
    assert!((st_f64(&state, 1) - 3.25).abs() < 1e-12);

    // 16-bit (0x66) FNSTENV (14 B) / FLDENV (14 B) and FNSAVE (94 B) / FRSTOR (94 B)
    let env16_save = x86_code(&mut fixture, PC, &[0x66, 0xd9, 0x33]); // o16 fnstenv [ebx]
    let env16_load = x86_code(&mut fixture, PC + 3, &[0x66, 0xd9, 0x23]); // o16 fldenv [ebx]
    let save16 = x86_code(&mut fixture, PC + 6, &[0x66, 0xdd, 0x33]); // o16 fnsave [ebx]
    let load16 = x86_code(&mut fixture, PC + 9, &[0x66, 0xdd, 0x23]); // o16 frstor [ebx]
    let mut state = x86_state(&fixture, PC, STACK);
    state.gpr[3] = 0x4200;
    fixture.write_bytes(0x4200, &[0xaau8; 112]);
    push_st0(&mut state, 7.5);
    state.x87_status &= !1; // unmask IM to verify FNSTENV stores pre-mask FCW then sets FCW |= 0x3f
    let saved_status = state.x87_status;
    assert_eq!(
        fixture.execute(&env16_save, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(state.x87_status as u16, (saved_status as u16) | 0x3f);
    assert_eq!(fixture.read(0x4200) as u16, saved_status as u16); // FCW at +0
    assert_eq!(
        (fixture.read(0x4200) >> 16) as u16,
        (saved_status >> 16) as u16
    ); // FSW at +2
    assert_eq!(
        (fixture.read(0x4200) >> 32) as u16,
        (saved_status >> 32) as u16
    ); // FTW at +4
    assert_eq!(fixture.read(0x420e) as u8, 0xaa); // byte 14 untouched (14-byte header)
    state.x87_status = 0x037f | (0xffffu64 << 32);
    assert_eq!(
        fixture.execute(&env16_load, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(state.x87_status, saved_status);

    assert_eq!(
        fixture.execute(&save16, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(state.x87_status, 0x037f | (0xffffu64 << 32));
    assert_eq!(fixture.read(0x4200 + 94) as u8, 0xaa); // byte 94 untouched (94-byte image)
    assert_eq!(
        fixture.execute(&load16, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(state.x87_status, saved_status);
    assert!((st_f64(&state, 0) - 7.5).abs() < 1e-12);

    // Transcendentals: FSINCOS(0.5), FYL2X(y=3, x=8 -> 9), FYL2X/FYL2XP1 singularities, FPREM1(5.5, 2 -> -0.5), FXTRACT(6.0 -> exp=2, sig=1.5)
    let mut state = x86_state(&fixture, PC, STACK);
    push_st0(&mut state, 0.5);
    run_fallthrough(&mut fixture, &[0xd9, 0xfb], &mut state); // fsincos
    assert!((st_f64(&state, 0) - 0.5f64.cos()).abs() < 1e-12);
    assert!((st_f64(&state, 1) - 0.5f64.sin()).abs() < 1e-12);

    let mut state = x86_state(&fixture, PC, STACK);
    push_st0(&mut state, 3.0);
    push_st0(&mut state, 8.0);
    run_fallthrough(&mut fixture, &[0xd9, 0xf1], &mut state); // fyl2x
    assert!((st_f64(&state, 0) - 9.0).abs() < 1e-12);

    // FYL2X(y=-2, x=0) -> +inf + ZE; FYL2XP1(y=0, x=-1) -> NaN + IE only (no ZE)
    let mut state = x86_state(&fixture, PC, STACK);
    push_st0(&mut state, -2.0);
    push_st0(&mut state, 0.0);
    run_fallthrough(&mut fixture, &[0xd9, 0xf1], &mut state);
    assert_eq!(st_f64(&state, 0), f64::INFINITY);
    assert_eq!((state.x87_status >> 16) & 0x3f, 1 << 2);

    let mut state = x86_state(&fixture, PC, STACK);
    push_st0(&mut state, 0.0);
    push_st0(&mut state, -1.0);
    run_fallthrough(&mut fixture, &[0xd9, 0xf9], &mut state); // fyl2xp1
    assert!(st_f64(&state, 0).is_nan());
    assert_eq!((state.x87_status >> 16) & 0x3f, 1 << 0);

    let mut state = x86_state(&fixture, PC, STACK);
    push_st0(&mut state, 2.0);
    push_st0(&mut state, 5.5);
    run_fallthrough(&mut fixture, &[0xd9, 0xf5], &mut state); // fprem1
    assert!((st_f64(&state, 0) - (-0.5)).abs() < 1e-12);

    let mut state = x86_state(&fixture, PC, STACK);
    push_st0(&mut state, 6.0);
    run_fallthrough(&mut fixture, &[0xd9, 0xf4], &mut state); // fxtract
    assert!((st_f64(&state, 0) - 1.5).abs() < 1e-12);
    assert!((st_f64(&state, 1) - 2.0).abs() < 1e-12);
}

#[test]
fn x86_fxsave_vzeroupper_preserve_upper_regs_and_displaced_esp_wraps_32bit() {
    let mut fixture = Fixture::new(CAPACITY);

    // fxsave [ebx]; vzeroall -> preserves gpr[8..16] and q[8..16] / q[24..32]
    let code = x86_code(&mut fixture, PC, &[0x0f, 0xae, 0x03, 0xc5, 0xfc, 0x77]);
    let before = x86_state(&fixture, PC, STACK);
    let mut state = before.clone();
    state.gpr[3] = 0x4000;
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(state.gpr[8..16], before.gpr[8..16]);
    assert_eq!(state.q[8..16], before.q[8..16]);
    assert_eq!(state.q[24..32], before.q[24..32]);
    assert_eq!(state.q[0..8], [[0u8; 16]; 8]);
    assert_eq!(state.q[16..24], [[0u8; 16]; 8]);

    // PUSH EAX when ESP = 0 -> sub w4, w4, 4 yields 0xffff_fffc (unmapped), SIGSEGV must recover ESP = 0 (not 0x1_0000_0000)!
    let code = x86_code(&mut fixture, PC, &[0x50]);
    let mut state = x86_state(&fixture, PC, 0);
    let Stop::Fault(fault) = fixture.execute(&code, &mut state) else {
        panic!("push at ESP=0 must fault");
    };
    assert_eq!(fault.signal(), libc::SIGSEGV);
    assert_eq!(state.pc, PC);
    assert_eq!(state.gpr[4], 0);

    // Cross-page FRSTOR fault leaves FPU state untouched.
    let frstor = x86_code(&mut fixture, PC, &[0xdd, 0x23]);
    let mut state = x86_state(&fixture, PC, STACK);
    push_st0(&mut state, 1.25);
    state.gpr[3] = CAPACITY as u64 - 32;
    let before_fault = state.clone();
    let Stop::Fault(fault) = fixture.execute(&frstor, &mut state) else {
        panic!("cross-page FRSTOR must fault");
    };
    assert_eq!(fault.signal(), libc::SIGSEGV);
    assert_eq!(state, before_fault);

    // Isa::X86 recovery preserves upper 8 GPRs & Q8..Q15 from live native state (interwork contract).
    let saved = x86_state(&fixture, PC, STACK);
    let mut native = crate::recovery::NativeState {
        gpr: core::array::from_fn(|i| 0x7700_0000 | (i as u64)),
        sp: 0,
        pc: 0,
        flags: 0,
        q: core::array::from_fn(|i| [0x80 + i as u8; 16]),
        fpcr: 0,
        fpsr: 0,
        syndrome: None,
    };
    native.gpr[19..23].fill(0);
    let recovered = crate::recovery::Layout::default()
        .recover(crate::recovery::Pc::Guest(PC), &native, &saved, target())
        .unwrap();
    assert_eq!(recovered.gpr[8..16], native.gpr[8..16]);
    assert_eq!(recovered.q[8..16], native.q[8..16]);
}
