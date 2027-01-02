//! x87 块内缓存 Phase 2.5 验证：`FSQRT`、`FIST`/`FISTP`/`FISTTP` 不确定值、
//! `FCOM*`/`FTST` + `FNSTSW AX`、`FCOMI*` 与 `PC=0`（24 位单精度）快路径及逐字恢复。
use super::*;

#[test]
fn x87_cached_phase25_fsqrt_fist_indefinite_and_pc0_mode() {
    let mut fixture = Fixture::new(CAPACITY);

    // 1. FSQRT + FISTP m32 + FISTTP m32 + FIST m16 + FISTTP m16（正常与边界/溢出/NaN/Inf 不确定值）。
    // fld qword [rbx]; fsqrt; fist word [rbx+8]; fistp dword [rbx+12]
    let sqrt_fist: &[u8] = &[
        0xdd, 0x03, // fld qword [rbx]
        0xd9, 0xfa, // fsqrt
        0xdf, 0x53, 0x08, // fist word [rbx+8]
        0xdb, 0x5b, 0x0c, // fistp dword [rbx+12]
    ];
    let code = fixture.publish(Fixture::artifact(PC, sqrt_fist, target_native()));
    for (val, want_i16, want_i32) in [
        (9.0_f64, 3_i16 as u16, 3_i32 as u32),
        (6.25_f64, 2_i16 as u16, 2_i32 as u32), // sqrt(6.25)=2.5 -> RN-even = 2
        (12.25_f64, 4_i16 as u16, 4_i32 as u32), // sqrt(12.25)=3.5 -> RN-even = 4
        (-1.0_f64, 0x8000, 0x8000_0000),        // sqrt(-1) = NaN -> indefinite!
        (f64::INFINITY, 0x8000, 0x8000_0000),
    ] {
        fixture.write_bytes(SLOT as usize, &val.to_bits().to_le_bytes());
        fixture.write_bytes(SLOT as usize + 8, &0u64.to_le_bytes());
        let mut state = with_pc2(input(&fixture), 0x027f);
        assert_eq!(
            fixture.execute(&code, &mut state),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(fixture.read(SLOT + 8) as u16, want_i16, "val={val} i16");
        assert_eq!(fixture.read(SLOT + 12) as u32, want_i32, "val={val} i32");
        assert_eq!((state.x87_status >> 32) & 0xffff, 0xffff);
    }

    // 精确核对 FISTP（RN-even）vs FISTTP（truncate）在半整边界 +32767.5 / +2147483647.5 / -2147483649.0。
    // fld qword [rbx]; fist word [rbx+8]; fist dword [rbx+12]; fld st0; fisttp word [rbx+16]; fisttp dword [rbx+20]
    let fist_vs_fisttp: &[u8] = &[
        0xdd, 0x03, // fld qword [rbx]
        0xdf, 0x53, 0x08, // fist word [rbx+8]
        0xdb, 0x53, 0x0c, // fist dword [rbx+12]
        0xd9, 0xc0, // fld st0
        0xdf, 0x4b, 0x10, // fisttp word [rbx+16]
        0xdb, 0x4b, 0x14, // fisttp dword [rbx+20]
    ];
    let code = fixture.publish(Fixture::artifact(PC, fist_vs_fisttp, target_native()));
    for (val, rn16, rn32, rz16, rz32) in [
        (32767.5_f64, 0x8000, 32768, 32767, 32767),
        (
            -32768.0_f64,
            0x8000,
            (-32768_i32) as u32,
            0x8000,
            (-32768_i32) as u32,
        ),
        (2147483647.5_f64, 0x8000, 0x8000_0000, 0x8000, 0x7fff_ffff),
        (-2147483648.5_f64, 0x8000, 0x8000_0000, 0x8000, 0x8000_0000),
        (-2147483649.0_f64, 0x8000, 0x8000_0000, 0x8000, 0x8000_0000),
        (f64::NAN, 0x8000, 0x8000_0000, 0x8000, 0x8000_0000),
        (f64::NEG_INFINITY, 0x8000, 0x8000_0000, 0x8000, 0x8000_0000),
    ] {
        fixture.write_bytes(SLOT as usize, &val.to_bits().to_le_bytes());
        let mut state = with_pc2(input(&fixture), 0x027f);
        assert_eq!(
            fixture.execute(&code, &mut state),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(fixture.read(SLOT + 8) as u16, rn16, "val={val} fist i16");
        assert_eq!(fixture.read(SLOT + 12) as u32, rn32, "val={val} fist i32");
        assert_eq!(fixture.read(SLOT + 16) as u16, rz16, "val={val} fisttp i16");
        assert_eq!(fixture.read(SLOT + 20) as u32, rz32, "val={val} fisttp i32");
    }

    // 2. PC=0（24 位单精度，FCW=0x007f）：FLD m64 -> FSTP m64 无损保留 53 位；
    //    FDIV + FSQRT 命中缓存段并按 24 位舍入；PC=3（0x037f）仍走冷路径保留 64 位尾数。
    let copy_m64: &[u8] = &[0xdd, 0x03, 0xdd, 0x5b, 0x08]; // fld qword [rbx]; fstp qword [rbx+8]
    let third = 1.0_f64 / 3.0;
    fixture.write_bytes(SLOT as usize, &third.to_bits().to_le_bytes());
    let state = with_pc2(input(&fixture), 0x007f);
    let _ = execute(&mut fixture, copy_m64, &state);
    assert_eq!(
        fixture.read(SLOT + 8),
        third.to_bits(),
        "PC=0 FLD m64 -> FSTP m64 must preserve all 53 mantissa bits"
    );

    // fld qword [rbx]; fsqrt; fstp qword [rbx+8]（2.0 的平方根在 PC=0 下必须按 24 位舍入，PC=2 按 53 位）。
    let sqrt_m64: &[u8] = &[0xdd, 0x03, 0xd9, 0xfa, 0xdd, 0x5b, 0x08];
    fixture.write_bytes(SLOT as usize, &2.0_f64.to_bits().to_le_bytes());
    let state_pc0 = with_pc2(input(&fixture), 0x007f);
    let _ = execute(&mut fixture, sqrt_m64, &state_pc0);
    assert_eq!(
        fixture.read(SLOT + 8),
        f64::from(2.0_f32.sqrt()).to_bits(),
        "PC=0 FSQRT must round to 24-bit precision"
    );
    let state_pc2 = with_pc2(input(&fixture), 0x027f);
    let _ = execute(&mut fixture, sqrt_m64, &state_pc2);
    assert_eq!(
        fixture.read(SLOT + 8),
        2.0_f64.sqrt().to_bits(),
        "PC=2 FSQRT must retain 53-bit precision"
    );
}

#[test]
fn x87_cached_phase25_compare_fnstsw_fcomi_and_every_trap_word_recovery() {
    let mut fixture = Fixture::new(CAPACITY);

    // 1. FLD + FCOMP + FNSTSW AX：核对全部 4 种比较结果与实时 TOP（含非零净栈深）及 C1=0。
    // fld qword [rbx]; fld qword [rbx+8]; fcomp qword [rbx+16]; fnstsw ax
    // 入口 TOP=0 -> fld(7) -> fld(6) -> fcomp(7)：AX 中的 TOP 必须为 7（而非入口 0），C1 必须为 0！
    let fcomp_sw: &[u8] = &[
        0xdd, 0x03, // fld qword [rbx]
        0xdd, 0x43, 0x08, // fld qword [rbx+8]
        0xdc, 0x5b, 0x10, // fcomp qword [rbx+16]
        0xdf, 0xe0, // fnstsw ax
    ];
    let code = fixture.publish(Fixture::artifact(PC, fcomp_sw, target_native()));
    fixture.write_bytes(SLOT as usize, &10.0_f64.to_bits().to_le_bytes());
    for (a, b, want_cc) in [
        (1.0_f64, 2.0_f64, 0x0100_u16),  // < : C0=1
        (2.0_f64, 2.0_f64, 0x4000_u16),  // ==: C3=1
        (3.0_f64, 2.0_f64, 0x0000_u16),  // > : all 0
        (f64::NAN, 2.0_f64, 0x4500_u16), // unordered: C3|C2|C0
    ] {
        fixture.write_bytes(SLOT as usize + 8, &a.to_bits().to_le_bytes());
        fixture.write_bytes(SLOT as usize + 16, &b.to_bits().to_le_bytes());
        let mut state = with_pc2(input(&fixture), 0x027f);
        state.x87_status |= 1 << 25; // C1=1 before compare
        state.gpr[0] = 0xaaaa_bbbb_cccc_0000;
        assert_eq!(
            fixture.execute(&code, &mut state),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        let ax = state.gpr[0] as u16;
        assert_eq!(ax & 0x4700, want_cc, "a={a} b={b} C0..C3");
        assert_eq!((ax >> 11) & 7, 7, "FNSTSW AX must report live TOP=7");
        assert_eq!((state.x87_status >> 27) & 7, 7);
    }

    // 2. FLD + FCOMIP + 保留 SF/OF/AF（含入口已有未物化延迟标志回退慢路径）。
    // fld qword [rbx]; fld qword [rbx+8]; fcomip st0, st1; fstp st0
    let fcomip: &[u8] = &[
        0xdd, 0x03, // fld qword [rbx] (b)
        0xdd, 0x43, 0x08, // fld qword [rbx+8] (a)
        0xdf, 0xf1, // fcomip st0, st1 (compare a vs b, pop a)
        0xdd, 0xd8, // fstp st0 (pop b)
    ];
    let code = fixture.publish(Fixture::artifact(PC, fcomip, target_native()));
    for (a, b, want_flags) in [
        (1.0_f64, 2.0_f64, 0x01_u64),
        (2.0_f64, 2.0_f64, 0x40_u64),
        (3.0_f64, 2.0_f64, 0x00_u64),
        (f64::NAN, 2.0_f64, 0x45_u64),
    ] {
        fixture.write_bytes(SLOT as usize, &b.to_bits().to_le_bytes());
        fixture.write_bytes(SLOT as usize + 8, &a.to_bits().to_le_bytes());
        let mut state = with_pc2(input(&fixture), 0x027f);
        state.flags = 0x0892; // OF=1, SF=1, AF=1 must be preserved!
        assert_eq!(
            fixture.execute(&code, &mut state),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(state.flags & 0x08d5, 0x0890 | want_flags, "a={a} b={b}");
    }
    // 入口带未物化延迟标志（SUB 0 - 1 -> SF=1, AF=1, OF=0）走慢路径精确物化并保留 SF/AF。
    fixture.write_bytes(SLOT as usize, &2.0_f64.to_bits().to_le_bytes());
    fixture.write_bytes(SLOT as usize + 8, &3.0_f64.to_bits().to_le_bytes());
    let mut state = with_pc2(input(&fixture), 0x027f);
    state.flags = 0x0202;
    state.deferred = crate::runtime::tests::x64_fixture::DEFERRED_SUB;
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(
        state.flags & 0x08d5,
        0x0090,
        "slow_run must preserve materialized SF|AF"
    );

    // 3. 逐字陷阱恢复核对（含 FSQRT + FCOMI + FISTP + FCOMP + FNSTSW AX 全链路）。
    let seq: &[u8] = &[
        0xdd, 0x03, // +0: fld qword [rbx]       (ST0 = 9.0)
        0xd9, 0xfa, // +2: fsqrt                 (ST0 = 3.0)
        0xd9, 0xe8, // +4: fld1                  (ST0 = 1.0, ST1 = 3.0)
        0xdf, 0xf1, // +6: fcomip st0, st1       (1.0 < 3.0 -> CF=1, pop -> ST0 = 3.0)
        0xdb, 0x53, 0x08, // +8: fist dword [rbx+8] (writes 3)
        0xd9, 0xe4, // +11: ftst                 (3.0 > 0 -> C0=C2=C3=0)
        0xdf, 0xe0, // +13: fnstsw ax
    ];
    let artifact = Fixture::artifact(PC, seq, target_native());
    let offsets = [0u64, 2, 4, 6, 8, 11, 13, 15];
    fixture.write_bytes(SLOT as usize, &9.0_f64.to_bits().to_le_bytes());
    fixture.write_bytes(SLOT as usize + 8, &0u32.to_le_bytes());
    let mut s0 = with_pc2(input(&fixture), 0x027f);
    s0.flags = 0x0202;
    let mut reference_states = vec![s0.clone()];
    let precise = target_precise();
    let mut cur = s0.clone();
    for win in offsets.windows(2) {
        let step = fixture.publish(Fixture::artifact(
            PC + win[0],
            &seq[win[0] as usize..win[1] as usize],
            precise,
        ));
        assert_eq!(
            fixture.execute(&step, &mut cur),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        cur.x87_status &= !(0x20 << 16);
        reference_states.push(cur.clone());
    }
    fixture.for_each_trap_word(
        &artifact,
        TrapConfig::new("x87-phase25-cached"),
        |fixture| {
            fixture.write_bytes(SLOT as usize, &9.0_f64.to_bits().to_le_bytes());
            fixture.write_bytes(SLOT as usize + 8, &0u32.to_le_bytes());
            (s0.clone(), &reference_states)
        },
        |_, offset, actual, states| {
            let idx = offsets
                .iter()
                .position(|&off| PC + off == actual.pc)
                .unwrap_or_else(|| panic!("unexpected pc={:#x} at offset={offset}", actual.pc));
            let mut want = states[idx].clone();
            let mut got = actual.clone();
            for phys in 0..8usize {
                if ((want.x87_status >> (32 + phys * 2)) & 3) == 3 {
                    want.x87[phys] = [0; 16];
                    got.x87[phys] = [0; 16];
                }
            }
            assert_eq!(got, want, "phase25 mismatch at offset={offset} idx={idx}");
        },
        |_, _, actual, states| {
            let mut want = states.last().unwrap().clone();
            let mut got = actual.clone();
            for phys in 0..8usize {
                if ((want.x87_status >> (32 + phys * 2)) & 3) == 3 {
                    want.x87[phys] = [0; 16];
                    got.x87[phys] = [0; 16];
                }
            }
            assert_eq!(got, want);
        },
    );
}
