//! F16C `VCVTPH2PS` / `VCVTPS2PH`（128/256、寄存器/内存、imm8/MXCSR.RC、快慢双路径与故障边界）验证。
use super::x64_fixture::Fixture;
use super::x64_simd::{CAPACITY, PC, SLOT, state};
use super::*;
use crate::target::X64FastRound;

fn pack_u16(v: [u16; 8]) -> [u8; 16] {
    core::array::from_fn(|i| v[i / 2].to_le_bytes()[i % 2])
}

fn pack_u32(v: [u32; 4]) -> [u8; 16] {
    core::array::from_fn(|i| v[i / 4].to_le_bytes()[i % 4])
}

#[test]
fn vcvtph2ps_128_and_256_register_and_memory_fast_and_precise() {
    let halves: [u16; 8] = [
        0x0000, // +0.0
        0x8000, // -0.0
        0x0001, // 2^-24 (min subnormal)
        0x3c00, // 1.0
        0xc000, // -2.0
        0x7bff, // 65504.0 (max normal)
        0x7c00, // +Inf
        0x7e01, // QNaN
    ];
    let want: [u32; 8] = [
        0x0000_0000,
        0x8000_0000,
        0x3380_0000,
        1.0_f32.to_bits(),
        (-2.0_f32).to_bits(),
        65504.0_f32.to_bits(),
        0x7f80_0000,
        0x7fc0_2000,
    ];
    let mut fixture = Fixture::new(CAPACITY);
    fixture.write_bytes(SLOT as usize, &pack_u16(halves));

    for fast_nan in [true, false] {
        let compile_target = target().with_x64_fast_nan(fast_nan);
        for (wide, bytes) in [
            (false, &[0xc4, 0xe2, 0x79, 0x13, 0xd1][..]), // vcvtph2ps xmm2, xmm1
            (true, &[0xc4, 0xe2, 0x7d, 0x13, 0xd1][..]),  // vcvtph2ps ymm2, xmm1
            (false, &[0xc4, 0xe2, 0x79, 0x13, 0x13][..]), // vcvtph2ps xmm2, [rbx]
            (true, &[0xc4, 0xe2, 0x7d, 0x13, 0x13][..]),  // vcvtph2ps ymm2, [rbx]
        ] {
            let mut before = state(&fixture);
            before.gpr[3] = SLOT;
            before.q[1] = pack_u16(halves);
            before.q[18] = [0xdd; 16];
            let code = fixture.publish(Fixture::artifact(PC, bytes, compile_target));
            let mut actual = before;
            assert_eq!(
                fixture.execute(&code, &mut actual),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_eq!(actual.q[2], pack_u32(want[0..4].try_into().unwrap()));
            if wide {
                assert_eq!(actual.q[18], pack_u32(want[4..8].try_into().unwrap()));
            } else {
                assert_eq!(actual.q[18], [0; 16]);
            }
        }
    }
}

#[test]
fn vcvtps2ph_rounding_modes_and_memory_destination() {
    let mut fixture = Fixture::new(CAPACITY);
    let one_half_ulp = 1.0004883_f32.to_bits(); // 1.0 + 2^-11 (exact midpoint between 0x3c00 & 0x3c01)
    let f32_lo = [
        one_half_ulp,
        70000.0_f32.to_bits(),
        (-1.5_f32).to_bits(),
        0x3380_0000,
    ];
    let f32_hi = [
        2.0_f32.to_bits(),
        0.0_f32.to_bits(),
        (-0.0_f32).to_bits(),
        f32::INFINITY.to_bits(),
    ];

    for precise in [false, true] {
        let compile_target = if precise {
            target()
                .with_x64_fast_nan(false)
                .with_x64_fast_round(X64FastRound::Precise)
        } else {
            target()
        };
        // imm8=0 (RN), imm8=2 (RP), imm8=3 (RZ), imm8=4 (use MXCSR.RC=RP=0x4000)
        for (imm8, mxcsr, want0, want1) in [
            (0u8, 0x1f80u64, 0x3c00u16, 0x7c00u16),
            (2, 0x1f80, 0x3c01, 0x7c00),
            (3, 0x1f80, 0x3c00, 0x7bff),
            (4, 0x5f80, 0x3c01, 0x7c00),
        ] {
            let fpcr = Fixture::mxcsr_fpcr(0, mxcsr);
            // 256-bit reg dest: VCVTPS2PH xmm2, ymm1, imm8 (C4 E3 7D 1D CA imm8)
            let bytes = [0xc4, 0xe3, 0x7d, 0x1d, 0xca, imm8];
            let mut before = state(&fixture);
            before.q[1] = pack_u32(f32_lo);
            before.q[17] = pack_u32(f32_hi);
            before.q[18] = [0xee; 16];
            before.mxcsr = mxcsr;
            before.fpcr = fpcr;
            let code = fixture.publish(Fixture::artifact(PC, &bytes, compile_target));
            let mut actual = before;
            assert_eq!(
                fixture.execute(&code, &mut actual),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            let want = pack_u16([want0, want1, 0xbe00, 0x0001, 0x4000, 0x0000, 0x8000, 0x7c00]);
            assert_eq!(actual.q[2], want, "precise={precise} imm8={imm8}");
            assert_eq!(actual.q[18], [0; 16], "VCVTPS2PH must zero ymm high");
            if precise {
                assert_eq!(actual.mxcsr & 0x3f, 0x28, "OE|PE expected");
            }

            // 128-bit memory dest (m64): VCVTPS2PH [rbx+1], xmm1, imm8 (C4 E3 79 1D 0B imm8)
            let mem_bytes = [0xc4, 0xe3, 0x79, 0x1d, 0x0b, imm8];
            fixture.write_bytes((SLOT + 1) as usize, &[0xff; 16]);
            let mut before = state(&fixture);
            before.gpr[3] = SLOT + 1;
            before.q[1] = pack_u32(f32_lo);
            before.mxcsr = mxcsr;
            before.fpcr = fpcr;
            let code = fixture.publish(Fixture::artifact(PC, &mem_bytes, compile_target));
            let mut actual = before;
            assert_eq!(
                fixture.execute(&code, &mut actual),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_eq!(
                &fixture.bytes()[(SLOT + 1) as usize..(SLOT + 9) as usize],
                &want[..8],
                "mem m64 precise={precise} imm8={imm8}"
            );
            assert_eq!(
                &fixture.bytes()[(SLOT + 9) as usize..(SLOT + 17) as usize],
                &[0xff; 8],
                "128-bit VCVTPS2PH must only store 8 bytes"
            );
        }
    }
}

#[test]
fn vcvtps2ph_precise_store_fault_and_unmasked_xm() {
    let mut fixture = Fixture::new(CAPACITY);
    let f32_lo = [
        1.0004883_f32.to_bits(),
        70000.0_f32.to_bits(),
        (-1.5_f32).to_bits(),
        0x3380_0000,
    ];
    let precise_target = target()
        .with_x64_fast_nan(false)
        .with_x64_fast_round(X64FastRound::Precise);
    let mem_bytes = [0xc4, 0xe3, 0x79, 0x1d, 0x0b, 0x00];
    let code = fixture.publish(Fixture::artifact(PC, &mem_bytes, precise_target));
    let mut before = state(&fixture);
    before.gpr[3] = CAPACITY as u64 - 2; // crosses past reservation end -> fault
    before.q[1] = pack_u32(f32_lo);
    before.mxcsr = 0x1f80;
    let mut actual = before.clone();
    assert!(matches!(
        fixture.execute(&code, &mut actual),
        Stop::Fault(_)
    ));
    assert_eq!(actual.mxcsr, 0x1f80, "store fault must not dirty MXCSR");

    before.gpr[3] = SLOT;
    before.mxcsr = 0x1b80; // unmask OE (bit 10)
    let mut actual = before.clone();
    let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
        panic!("unmasked VCVTPS2PH OE did not fault")
    };
    assert_eq!(fault.signal(), libc::SIGFPE);
    assert_eq!(actual.mxcsr, before.mxcsr);
}

#[test]
fn vcvtps2ph_precise_tininess_after_rounding_and_unmasked_um() {
    let mut fixture = Fixture::new(CAPACITY);
    let precise_target = target()
        .with_x64_fast_nan(false)
        .with_x64_fast_round(X64FastRound::Precise);
    // VCVTPS2PH xmm2, xmm1, 0 (RN)
    let bytes = [0xc4, 0xe3, 0x79, 0x1d, 0xca, 0x00];
    let code = fixture.publish(Fixture::artifact(PC, &bytes, precise_target));

    for (input, mxcsr, want_flags) in [
        (0x387f_ffff_u32, 0x1f80_u64, 0x20_u64),
        (0x387f_f000, 0x1780, 0x20),
        (0x387f_e000, 0x1f80, 0x30),
    ] {
        let mut s = state(&fixture);
        s.q[1] = pack_u32([input, 0, 0, 0]);
        s.mxcsr = mxcsr;
        s.fpcr = Fixture::mxcsr_fpcr(0, mxcsr);
        assert_eq!(
            fixture.execute(&code, &mut s),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(u16::from_le_bytes([s.q[2][0], s.q[2][1]]), 0x0400);
        assert_eq!(s.mxcsr & 0x3f, want_flags);
    }

    // 0x387fe000 IS tiny after rounding -> unmasked UM (0x1780) delivers SIGFPE without dirtying MXCSR.
    let mut before = state(&fixture);
    before.q[1] = pack_u32([0x387f_e000, 0, 0, 0]);
    before.mxcsr = 0x1780;
    before.fpcr = Fixture::mxcsr_fpcr(0, 0x1780);
    let mut actual = before.clone();
    let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
        panic!("unmasked VCVTPS2PH UE on 0x387fe000 did not fault")
    };
    assert_eq!(fault.signal(), libc::SIGFPE);
    assert_eq!(actual.mxcsr, before.mxcsr);
}

#[test]
fn vcvtps2ph_fast_same_register_every_word_resumes_cleanly() {
    // VCVTPS2PH xmm0, ymm0, 0 (dst == source == 0，覆盖写低 128 位后清高半部窗口的异步信号恢复)。
    let bytes = [0xc4, 0xe3, 0x7d, 0x1d, 0xc0, 0x00];
    Fixture::every_word_resumes(CAPACITY, PC, 0x4000, &bytes, |_, state| {
        state.q[0] = pack_u32([
            1.5_f32.to_bits(),
            (-2.0_f32).to_bits(),
            3.25_f32.to_bits(),
            0.5_f32.to_bits(),
        ]);
        state.q[16] = pack_u32([
            4.0_f32.to_bits(),
            (-6.5_f32).to_bits(),
            8.0_f32.to_bits(),
            0.25_f32.to_bits(),
        ]);
    });
}
