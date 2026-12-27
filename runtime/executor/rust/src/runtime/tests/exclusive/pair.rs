use super::*;
use crate::{
    frontend::decode,
    ir::{ExitKind, Operation, Register, Value, Width},
    source::Isa,
    target::A64Features,
};

fn ldxp(size: u32, acquire: bool, base: u32, first: u32, second: u32) -> u32 {
    0x087f_0000 | (size << 30) | (u32::from(acquire) << 15) | (second << 10) | (base << 5) | first
}

fn stxp(size: u32, release: bool, status: u32, base: u32, first: u32, second: u32) -> u32 {
    0x0820_0000
        | (size << 30)
        | (status << 16)
        | (u32::from(release) << 15)
        | (second << 10)
        | (base << 5)
        | first
}

#[test]
fn decodes_wine_ldaxp_and_enforces_overlap_rules() {
    // Observed in Hangover 11.16 ntdll.dll at 0x37ff9dd958: [0d, a4, 7f, c8].
    let wine_word = u32::from_le_bytes([0x0d, 0xa4, 0x7f, 0xc8]);
    assert_eq!(wine_word, ldxp(3, true, 0, 13, 9));
    let decoded = decode(
        Isa::A64,
        &wine_word.to_le_bytes(),
        PC,
        A64Features::new(false, false),
    )
    .unwrap();
    assert_eq!(
        decoded.operation,
        Operation::ExclusiveLoadPair {
            destinations: [Register::Gpr(13), Register::Gpr(9)],
            base: Register::Gpr(0),
            width: Width::Double,
            acquire: true,
        }
    );

    // Non-canonical Rs bits are ignored on load pairs, matching LDXR.
    let rs_word = ldxp(2, false, 31, 1, 2) & !(0x1f << 16) | (5 << 16);
    assert_eq!(
        decode(
            Isa::A64,
            &rs_word.to_le_bytes(),
            PC,
            A64Features::new(false, false)
        )
        .unwrap()
        .operation,
        Operation::ExclusiveLoadPair {
            destinations: [Register::Gpr(1), Register::Gpr(2)],
            base: Register::Sp,
            width: Width::Word,
            acquire: false,
        }
    );

    for word in [
        ldxp(3, false, 0, 4, 4),      // LDPOVERLAP
        ldxp(2, true, 0, 31, 31),     // LDPOVERLAP with ZR
        stxp(3, false, 1, 0, 1, 2),   // DATAOVERLAP first
        stxp(3, true, 2, 0, 1, 2),    // DATAOVERLAP second
        stxp(2, false, 0, 0, 1, 2),   // BASEOVERLAP
        stxp(3, false, 31, 0, 31, 2), // DATAOVERLAP with ZR
    ] {
        assert_eq!(
            decode(
                Isa::A64,
                &word.to_le_bytes(),
                PC,
                A64Features::new(false, false)
            )
            .unwrap()
            .operation,
            Operation::Exit {
                kind: ExitKind::UndefinedInstruction,
                target: Value::Immediate(PC),
                condition: None,
            },
            "word={word:#010x}"
        );
    }

    // STXP allows sources[0] == sources[1] and WZR status with SP base.
    assert_eq!(
        decode(
            Isa::A64,
            &stxp(3, true, 31, 31, 7, 7).to_le_bytes(),
            PC,
            A64Features::new(false, false),
        )
        .unwrap()
        .operation,
        Operation::ExclusiveStorePair {
            status: Register::Zero,
            sources: [Register::Gpr(7), Register::Gpr(7)],
            base: Register::Sp,
            width: Width::Double,
            release: true,
        }
    );

    // Sub-word and ordered variants remain rejected as unimplemented LSE encodings.
    for word in [0x087f_0001u32, 0x487f_0001, 0xc8ff_0001] {
        let err = decode(
            Isa::A64,
            &word.to_le_bytes(),
            PC,
            A64Features::new(false, false),
        )
        .unwrap_err();
        assert!(format!("{err:?}").contains("LSE"), "{word:#010x}: {err:?}");
    }
}

#[test]
fn ldxp_stxp_retry_covers_widths_reserved_pressure_and_sp_base() {
    if Fixture::child("pair::ldxp_stxp_retry_covers_widths_reserved_pressure_and_sp_base") {
        return;
    }
    let second_initial = 0x1122_3344_5566_7788u64;
    let new_lo = 0xdead_beef_cafe_babeu64;
    let new_hi = 0x0123_4567_89ab_cdefu64;
    let mut fixture = Fixture::new();

    // Cover Word & Double, ordinary + reserved GPRs (forcing both temp lanes), and SP base.
    for (size, acquire, release, base, lo, hi, status) in [
        (3, true, true, 0u32, 13u32, 9u32, 10u32),
        (2, false, false, 16, 17, 18, 27),
        (3, true, true, 27, 16, 17, 18),
        (2, true, false, 16, 18, 17, 28),
        (3, false, true, 31, 16, 17, 31),
        (3, true, true, 2, 16, 16, 28),
    ] {
        let is_stxp_dup = lo == hi;
        let words = vec![
            ldxp(size, acquire, base, 4, 5),
            stxp(size, release, status, base, lo, hi),
        ];
        let code = Fixture::code(&words);
        let mut state = frame(Isa::A64);
        state.pc = PC;
        state.flags = 0xb000_0000;
        if base == 31 {
            state.sp = OFFSET;
        } else {
            state.gpr[base as usize] = OFFSET;
        }
        state.gpr[lo as usize] = new_lo;
        if !is_stxp_dup {
            state.gpr[hi as usize] = new_hi;
        }
        let step = if size == 3 { 8u64 } else { 4u64 };
        let mask = if size == 3 { u64::MAX } else { 0xffff_ffff };
        let addr = (fixture.guest.base() + OFFSET) as *mut u8;
        // SAFETY: `fixture.guest` is mapped and writable with room for two 8-byte lanes at OFFSET.
        unsafe {
            if size == 3 {
                addr.cast::<u64>().write(INITIAL);
                addr.add(step as usize).cast::<u64>().write(second_initial);
            } else {
                addr.cast::<u32>().write(INITIAL as u32);
                addr.add(step as usize)
                    .cast::<u32>()
                    .write(second_initial as u32);
            }
        }
        fixture.execute(&code, &mut state);
        assert_eq!(state.pc, PC + words.len() as u64 * 4);
        assert_eq!(state.gpr[4], INITIAL & mask);
        assert_eq!(state.gpr[5], second_initial & mask);
        if status != 31 {
            assert_eq!(
                state.gpr[status as usize], 0,
                "size={size} base={base} status={status}"
            );
        }
        let stored_lo = new_lo;
        let stored_hi = if is_stxp_dup { new_lo } else { new_hi };
        // SAFETY: same mapped writable reservation page.
        let (got_lo, got_hi) = unsafe {
            if size == 3 {
                (
                    addr.cast::<u64>().read(),
                    addr.add(step as usize).cast::<u64>().read(),
                )
            } else {
                (
                    u64::from(addr.cast::<u32>().read()),
                    u64::from(addr.add(step as usize).cast::<u32>().read()),
                )
            }
        };
        assert_eq!(got_lo, stored_lo & mask);
        assert_eq!(got_hi, stored_hi & mask);
    }

    // Word LDXP directly into reserved pair (x16, x17) exercises committing x17 before x16.
    let words = vec![ldxp(2, true, 0, 16, 17)];
    let code = Fixture::code(&words);
    let mut state = frame(Isa::A64);
    state.pc = PC;
    state.gpr[0] = OFFSET;
    state.gpr[16] = u64::MAX;
    state.gpr[17] = u64::MAX;
    let addr = (fixture.guest.base() + OFFSET) as *mut u32;
    // SAFETY: mapped writable reservation page.
    unsafe {
        addr.write(INITIAL as u32);
        addr.add(1).write(second_initial as u32);
    }
    fixture.execute(&code, &mut state);
    assert_eq!(state.gpr[16], INITIAL & 0xffff_ffff);
    assert_eq!(state.gpr[17], second_initial & 0xffff_ffff);

    // CLREX breaks the monitor so STXP returns 1 and leaves memory untouched.
    let words = vec![
        ldxp(3, true, 27, 16, 17),
        0xd503_3f5f,
        stxp(3, true, 28, 27, 16, 17),
    ];
    let code = Fixture::code(&words);
    let mut state = frame(Isa::A64);
    state.pc = PC;
    state.gpr[27] = OFFSET;
    let addr = (fixture.guest.base() + OFFSET) as *mut u64;
    // SAFETY: mapped writable reservation page.
    unsafe {
        addr.write(INITIAL);
        addr.add(1).write(second_initial);
    }
    fixture.execute(&code, &mut state);
    assert_eq!(state.gpr[16], INITIAL);
    assert_eq!(state.gpr[17], second_initial);
    assert_eq!(state.gpr[28], 1);
    Fixture::complete();
}

#[test]
fn ldxp_fault_on_unmapped_page_preserves_guest_registers() {
    if Fixture::child("pair::ldxp_fault_on_unmapped_page_preserves_guest_registers") {
        return;
    }
    let mut fixture = Fixture::new();
    let words = vec![ldxp(3, true, 0, 16, 17)];
    let code = Fixture::code(&words);
    let mut state = frame(Isa::A64);
    state.pc = PC;
    state.gpr[0] = support::page_size() as u64; // guard page beyond the mapped RW page
    state.gpr[16] = 0xaaaa;
    state.gpr[17] = 0xbbbb;
    let before = state.clone();
    let stop = fixture.execute_raw(&code, &mut state);
    assert!(matches!(stop, Stop::Fault(_)), "stop={stop:?}");
    assert_eq!(state.pc, PC);
    assert_eq!(state.gpr[0], before.gpr[0]);
    assert_eq!(state.gpr[16], before.gpr[16]);
    assert_eq!(state.gpr[17], before.gpr[17]);
    Fixture::complete();
}
