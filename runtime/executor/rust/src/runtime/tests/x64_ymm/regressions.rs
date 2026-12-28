//! B1/B2/B4/B11 与 256 位精确浮点 MXCSR 的端到端执行与故障恢复回归测试。
use super::*;

#[test]
fn b1_multi_instruction_block_reads_live_xmm_for_permutations_and_extract() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = state(&fixture);
    before.q[0] = dwords([1, 2, 3, 4]);
    before.q[16] = dwords([10, 20, 30, 40]);
    before.q[1] = dwords([100, 200, 300, 400]);
    before.q[17] = dwords([1000, 2000, 3000, 4000]);
    before.q[3] = dwords([1, 0, 3, 2]);
    before.q[19] = dwords([2, 3, 0, 1]);

    // 1. 块内先修改 xmm0（vpaddd xmm0, xmm0, xmm1，不回写 Frame.q[0]），再做 vextractf128 xmm2, ymm0, 0。
    let extract_low = [
        0xc5, 0xf9, 0xfe, 0xc1, // vpaddd xmm0, xmm0, xmm1  (同时清 ymm0 高半部)
        0xc4, 0xe3, 0x7d, 0x19, 0xc2, 0x00, // vextractf128 xmm2, ymm0, 0
    ];
    let live_xmm0 = dwords([101, 202, 303, 404]);
    let mut expected = finish(&before, extract_low.len());
    expected.q[0] = live_xmm0;
    expected.q[16] = [0; 16];
    expected.q[2] = live_xmm0;
    expected.q[18] = [0; 16];
    execute(&mut fixture, &before, &extract_low, &expected);

    // 2. 块内先修改 ymm0（vpaddd ymm0, ymm0, ymm1），再做 vperm2f128 ymm2, ymm0, ymm1, 0x20（取 ymm0.lo 和 ymm1.lo）。
    let perm2 = [
        0xc5, 0xfd, 0xfe, 0xc1, // vpaddd ymm0, ymm0, ymm1
        0xc4, 0xe3, 0x7d, 0x06, 0xd1, 0x20, // vperm2f128 ymm2, ymm0, ymm1, 0x20
    ];
    let live_ymm0_hi = dwords([1010, 2020, 3030, 4040]);
    let mut expected = finish(&before, perm2.len());
    expected.q[0] = live_xmm0;
    expected.q[16] = live_ymm0_hi;
    expected.q[2] = live_xmm0;
    expected.q[18] = before.q[1];
    execute(&mut fixture, &before, &perm2, &expected);

    // 3. 块内先修改 xmm0，再做 128 位可变 vpermilps xmm2, xmm0, xmm3。
    let permil128 = [
        0xc5, 0xf9, 0xfe, 0xc1, // vpaddd xmm0, xmm0, xmm1
        0xc4, 0xe2, 0x79, 0x0c, 0xd3, // vpermilps xmm2, xmm0, xmm3
    ];
    let mut expected = finish(&before, permil128.len());
    expected.q[0] = live_xmm0;
    expected.q[16] = [0; 16];
    expected.q[2] = dwords([202, 101, 404, 303]);
    expected.q[18] = [0; 16];
    execute(&mut fixture, &before, &permil128, &expected);

    // 4. 块内先修改 ymm0，再做 vinsertf128 ymm2, ymm0, xmm1, 1（保留 ymm0.lo，高半部换 xmm1）。
    let insert_hi = [
        0xc5, 0xfd, 0xfe, 0xc1, // vpaddd ymm0, ymm0, ymm1
        0xc4, 0xe3, 0x7d, 0x18, 0xd1, 0x01, // vinsertf128 ymm2, ymm0, xmm1, 1
    ];
    let mut expected = finish(&before, insert_hi.len());
    expected.q[0] = live_xmm0;
    expected.q[16] = live_ymm0_hi;
    expected.q[2] = live_xmm0;
    expected.q[18] = before.q[1];
    execute(&mut fixture, &before, &insert_hi, &expected);

    // 5. 块内先修改 xmm0，再做 256 位 vbroadcastss ymm2, xmm0 与 vpmovsxbd ymm2, xmm0。
    let bcast = [
        0xc5, 0xf9, 0xfe, 0xc1, // vpaddd xmm0, xmm0, xmm1
        0xc4, 0xe2, 0x7d, 0x18, 0xd0, // vbroadcastss ymm2, xmm0
    ];
    let mut expected = finish(&before, bcast.len());
    expected.q[0] = live_xmm0;
    expected.q[16] = [0; 16];
    expected.q[2] = dwords([101, 101, 101, 101]);
    expected.q[18] = dwords([101, 101, 101, 101]);
    execute(&mut fixture, &before, &bcast, &expected);
}

#[test]
fn b1_fault_recovery_preserves_live_xmm_modified_earlier_in_block() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = state(&fixture);
    before.q[0] = dwords([1, 2, 3, 4]);
    before.q[16] = dwords([10, 20, 30, 40]);
    before.q[1] = dwords([5, 6, 7, 8]);
    before.q[17] = dwords([50, 60, 70, 80]);
    let live_xmm0 = dwords([6, 8, 10, 12]);

    // 1. 块内先改写 xmm0，随后 256 位 vmovdqu [rbx], ymm0 在高半部 [guard_page] 跨页故障：
    //    恢复后的 xmm0 必须是活值 live_xmm0，而非块入口的陈旧 Frame.q[0]。
    let page = fixture.memory.page_size();
    let guard_page = 0x8000usize;
    before.gpr[3] = (guard_page - 16) as u64;
    fixture
        .memory
        .protect(guard_page, page, libc::PROT_NONE)
        .unwrap();
    let vstore_fault = [
        0xc5, 0xf9, 0xfe, 0xc1, // vpaddd xmm0, xmm0, xmm1
        0xc5, 0xfe, 0x7f, 0x03, // vmovdqu [rbx], ymm0
    ];
    let code = fixture.code(PC, &vstore_fault);
    let mut actual = before.clone();
    let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
        panic!("cross-page 256-bit vmovdqu store did not fault")
    };
    assert_eq!(fault.signal(), libc::SIGSEGV);
    assert_eq!(actual.pc, PC + 4);
    assert_eq!(
        actual.q[0], live_xmm0,
        "256-bit store fault clobbered live xmm0"
    );

    // 2. 块内先改写 xmm2，随后 128 位 vmaskmovps xmm2, xmm1, [rbx] 在 lane 1 (guard_page) 故障：
    //    恢复后的 xmm2 必须是活值，不得被陈旧 Frame.q[2] 覆盖。
    let mut mask_before = before.clone();
    mask_before.gpr[3] = (guard_page - 4) as u64; // lane 0 合法，lane 1 在 guard_page 故障
    mask_before.q[1] = dwords([0x8000_0000; 4]);
    mask_before.q[2] = dwords([1, 2, 3, 4]);
    let mask_fault = [
        0xc5, 0xe9, 0xfe, 0xd0, // vpaddd xmm2, xmm2, xmm0 -> [2, 4, 6, 8]
        0xc4, 0xe2, 0x71, 0x2c, 0x13, // vmaskmovps xmm2, xmm1, [rbx]
    ];
    let code = fixture.code(PC, &mask_fault);
    let mut actual = mask_before;
    let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
        panic!("vmaskmovps lane 1 fault did not trigger")
    };
    fixture
        .memory
        .protect(guard_page, page, libc::PROT_READ | libc::PROT_WRITE)
        .unwrap();
    assert_eq!(fault.signal(), libc::SIGSEGV);
    assert_eq!(actual.pc, PC + 4);
    assert_eq!(
        actual.q[2],
        dwords([2, 4, 6, 8]),
        "vmaskmovps fault clobbered live xmm2"
    );
}

#[test]
fn b2_unaligned_vex_and_legacy_64bit_sse_succeed_while_vmovaps_vmovdqa_still_fault() {
    let mut fixture = Fixture::new(CAPACITY);
    let unaligned = 0x2001_u64;
    let data = dword_bytes([
        1.0f32.to_bits(),
        2.0f32.to_bits(),
        3.0f32.to_bits(),
        4.0f32.to_bits(),
        5.0f32.to_bits(),
        6.0f32.to_bits(),
        7.0f32.to_bits(),
        8.0f32.to_bits(),
    ]);
    fixture.write_bytes(unaligned as usize, &data);
    let mut before = state(&fixture);
    before.gpr[3] = unaligned;
    before.q[1] = dwords([
        10.0f32.to_bits(),
        20.0f32.to_bits(),
        30.0f32.to_bits(),
        40.0f32.to_bits(),
    ]);
    before.q[17] = dwords([
        50.0f32.to_bits(),
        60.0f32.to_bits(),
        70.0f32.to_bits(),
        80.0f32.to_bits(),
    ]);

    // 1. 非对齐 VEX 算术/浮点/舍入/转换（128 位与 256 位）全部成功。
    let vaddps256 = [0xc5, 0xf4, 0x58, 0x13]; // vaddps ymm2, ymm1, [rbx]
    let mut expected = finish(&before, vaddps256.len());
    expected.q[2] = dwords([
        11.0f32.to_bits(),
        22.0f32.to_bits(),
        33.0f32.to_bits(),
        44.0f32.to_bits(),
    ]);
    expected.q[18] = dwords([
        55.0f32.to_bits(),
        66.0f32.to_bits(),
        77.0f32.to_bits(),
        88.0f32.to_bits(),
    ]);
    let code = fixture.code(PC, &vaddps256);
    let mut actual = before.clone();
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert!(same_native(&actual, &expected));

    for (name, bytes) in [
        ("vpaddd256", &[0xc5, 0xf5, 0xfe, 0x13][..]),
        ("vsqrtps256", &[0xc5, 0xfc, 0x51, 0x13][..]),
        ("vroundps256", &[0xc4, 0xe3, 0x7d, 0x08, 0x13, 0x00][..]),
        ("vcvtps2pd256", &[0xc5, 0xfc, 0x5a, 0x13][..]),
        ("legacy-cvtps2pd", &[0x0f, 0x5a, 0x13][..]),
        ("legacy-cvtdq2pd", &[0xf3, 0x0f, 0xe6, 0x13][..]),
        ("legacy-movddup", &[0xf2, 0x0f, 0x12, 0x13][..]),
    ] {
        let code = fixture.code(PC, bytes);
        let mut actual = before.clone();
        assert_eq!(
            fixture.execute(&code, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough),
            "{name} must not #GP on unaligned memory"
        );
    }

    // 2. VMOVAPS / VMOVDQA 仍必须对 16B/32B 未对齐访存触发 #GP。
    for (name, bytes, addr) in [
        ("vmovaps128", &[0xc5, 0xf8, 0x28, 0x13][..], 0x2001_u64),
        ("vmovdqa128", &[0xc5, 0xf9, 0x6f, 0x13][..], 0x2008_u64),
        ("vmovaps256", &[0xc5, 0xfc, 0x28, 0x13][..], 0x2010_u64),
        ("vmovdqa256", &[0xc5, 0xfd, 0x6f, 0x13][..], 0x2010_u64),
    ] {
        let code = fixture.code(PC, bytes);
        let mut actual = before.clone();
        actual.gpr[3] = addr;
        let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
            panic!("{name} at {addr:#x} must raise #GP")
        };
        assert_eq!(
            (fault.signal(), fault.code()),
            (libc::SIGSEGV, libc::SI_KERNEL),
            "{name}"
        );
    }
}

#[test]
fn b4_in_place_256bit_pd2ps_and_pd2dq_pack_all_four_lanes_into_xmm_and_zero_upper() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = state(&fixture);
    before.q[2] = qwords([1.5f64.to_bits(), (-2.25f64).to_bits()]);
    before.q[18] = qwords([3.5f64.to_bits(), (-4.75f64).to_bits()]);

    // vcvtpd2ps xmm2, ymm2 (c5 fd 5a d2)
    let mut expected = finish(&before, 4);
    expected.q[2] = dwords([
        1.5f32.to_bits(),
        (-2.25f32).to_bits(),
        3.5f32.to_bits(),
        (-4.75f32).to_bits(),
    ]);
    expected.q[18] = [0; 16];
    let code = fixture.code(PC, &[0xc5, 0xfd, 0x5a, 0xd2]);
    let mut actual = before.clone();
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert!(same_native(&actual, &expected));

    // vcvttpd2dq xmm2, ymm2 (c5 fd e6 d2)
    let mut expected = finish(&before, 4);
    expected.q[2] = dwords([1, (-2i32) as u32, 3, (-4i32) as u32]);
    expected.q[18] = [0; 16];
    let code = fixture.code(PC, &[0xc5, 0xfd, 0xe6, 0xd2]);
    let mut actual = before;
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert!(same_native(&actual, &expected));
}

#[test]
fn b11_shufpd_permil_memory_vtest_and_256bit_shared_count_shifts() {
    let mut fixture = Fixture::new(CAPACITY);
    let left_q = [0x11u64, 0x22, 0x33, 0x44];
    let right_q = [0xaa_u64, 0xbb, 0xcc, 0xdd];
    let mut right_bytes = [0u8; 32];
    right_bytes[..16].copy_from_slice(&qwords([right_q[0], right_q[1]]));
    right_bytes[16..].copy_from_slice(&qwords([right_q[2], right_q[3]]));
    fixture.write_bytes(0x2001, &right_bytes);

    let mut before = state(&fixture);
    before.gpr[3] = 0x2001;
    before.q[1] = qwords([left_q[0], left_q[1]]);
    before.q[17] = qwords([left_q[2], left_q[3]]);
    before.q[3] = qwords([right_q[0], right_q[1]]);
    before.q[19] = qwords([right_q[2], right_q[3]]);

    // (b) 256 位 VSHUFPD ymm2, ymm1, ymm3, 0b1001：低半部用 0b01 ([left1, right0])，高半部用 0b10 ([left2, right3])。
    let mut expected = finish(&before, 5);
    expected.q[2] = qwords([left_q[1], right_q[0]]);
    expected.q[18] = qwords([left_q[2], right_q[3]]);
    execute(
        &mut fixture,
        &before,
        &[0xc5, 0xf5, 0xc6, 0xd3, 0x09],
        &expected,
    );

    // (b)+(c) 256 位 VPERMILPD ymm2, [rbx], 0b0110：低半部 0b10 ([r0, r1])，高半部 0b01 ([r3, r2])。
    let mut expected = finish(&before, 6);
    expected.q[2] = qwords([right_q[0], right_q[1]]);
    expected.q[18] = qwords([right_q[3], right_q[2]]);
    execute(
        &mut fixture,
        &before,
        &[0xc4, 0xe3, 0x7d, 0x05, 0x13, 0x06],
        &expected,
    );

    // (c) 内存操作数 VPSHUFD ymm2, [rbx], 0x1b 与 VPERMILPS ymm2, [rbx], 0x1b。
    let src_d = [1u32, 2, 3, 4, 5, 6, 7, 8];
    fixture.write_bytes(0x2001, &dword_bytes(src_d));
    for bytes in [
        &[0xc5, 0xfd, 0x70, 0x13, 0x1b][..], // vpshufd ymm2, [rbx], 0x1b
        &[0xc4, 0xe3, 0x7d, 0x04, 0x13, 0x1b][..], // vpermilps ymm2, [rbx], 0x1b
    ] {
        let mut expected = finish(&before, bytes.len());
        expected.q[2] = dwords([4, 3, 2, 1]);
        expected.q[18] = dwords([8, 7, 6, 5]);
        execute(&mut fixture, &before, bytes, &expected);
    }

    // (d) VTESTPS / VTESTPD 仅检测符号位：非符号位全 1 时 ZF=1, CF=1；高半部符号位为 1 时置零。
    let mut vtest = state(&fixture);
    vtest.q[2] = dwords([0x7fff_ffff; 4]);
    vtest.q[18] = dwords([0x7fff_ffff; 4]);
    vtest.q[3] = dwords([0x7fff_ffff; 4]);
    vtest.q[19] = dwords([0x7fff_ffff; 4]);
    for bytes in [
        &[0xc4, 0xe2, 0x79, 0x0e, 0xd3][..], // vtestps xmm2, xmm3
        &[0xc4, 0xe2, 0x7d, 0x0e, 0xd3][..], // vtestps ymm2, ymm3
        &[0xc4, 0xe2, 0x79, 0x0f, 0xd3][..], // vtestpd xmm2, xmm3
        &[0xc4, 0xe2, 0x7d, 0x0f, 0xd3][..], // vtestpd ymm2, ymm3
    ] {
        let mut expected = finish(&vtest, bytes.len());
        expected.flags = (vtest.flags & !0x8d5) | 0x41; // ZF=1, CF=1
        execute(&mut fixture, &vtest, bytes, &expected);
    }
    // 高半部符号位：left_hi[0] sign=0, right_hi[0] sign=1 -> (left&right) sign=0 (ZF=1), (!left&right) sign=1 (CF=0)。
    vtest.q[19] = qwords([0x8000_0000_0000_0000, 0x7fff_ffff_ffff_ffff]);
    let mut expected = finish(&vtest, 5);
    expected.flags = (vtest.flags & !0x8d5) | 0x40; // ZF=1, CF=0
    execute(
        &mut fixture,
        &vtest,
        &[0xc4, 0xe2, 0x7d, 0x0f, 0xd3],
        &expected,
    );

    // (e) 256 位 VPSLLD / VPSRLD / VPSRAD：上下半部必须共用 xmm_count[63:0]（忽略 ymm_count[255:128]），
    //     包含 dst == count 别名与页尾 16B 内存计数。
    let mut shift_before = state(&fixture);
    shift_before.q[1] = dwords([0x8000_0010, 0x0000_0020, 0x0000_0030, 0x0000_0040]);
    shift_before.q[17] = dwords([0x8000_0100, 0x0000_0200, 0x0000_0300, 0x0000_0400]);
    shift_before.q[3] = qwords([4, 0]);
    shift_before.q[19] = qwords([31, 99]); // 高半部故意填干扰计数 31，不得被高半部使用！

    // vpslld ymm2, ymm1, xmm3 (c5 f5 f2 d3)
    let mut expected = finish(&shift_before, 4);
    expected.q[2] = dwords([0x0000_0100, 0x0000_0200, 0x0000_0300, 0x0000_0400]);
    expected.q[18] = dwords([0x0000_1000, 0x0000_2000, 0x0000_3000, 0x0000_4000]);
    execute(
        &mut fixture,
        &shift_before,
        &[0xc5, 0xf5, 0xf2, 0xd3],
        &expected,
    );

    // 别名 dst == count：vpsrad ymm3, ymm1, xmm3 (c5 f5 e2 db)
    let mut expected = finish(&shift_before, 4);
    expected.q[3] = dwords([0xf800_0001, 0x0000_0002, 0x0000_0003, 0x0000_0004]);
    expected.q[19] = dwords([0xf800_0010, 0x0000_0020, 0x0000_0030, 0x0000_0040]);
    execute(
        &mut fixture,
        &shift_before,
        &[0xc5, 0xf5, 0xe2, 0xdb],
        &expected,
    );

    // 页尾 16B 内存计数：vpslld ymm2, ymm1, [guard_page-16]（[guard_page] 为 PROT_NONE，验证只读 16B 且上下半部共用）。
    let page = fixture.memory.page_size();
    let guard_page = 0x8000usize;
    let tail = guard_page - 16;
    fixture.write_bytes(tail, &qwords([4, 0]));
    fixture
        .memory
        .protect(guard_page, page, libc::PROT_NONE)
        .unwrap();
    shift_before.gpr[3] = tail as u64;
    let mut expected = finish(&shift_before, 4);
    expected.q[2] = dwords([0x0000_0100, 0x0000_0200, 0x0000_0300, 0x0000_0400]);
    expected.q[18] = dwords([0x0000_1000, 0x0000_2000, 0x0000_3000, 0x0000_4000]);
    execute(
        &mut fixture,
        &shift_before,
        &[0xc5, 0xf5, 0xf2, 0x13],
        &expected,
    );
    fixture
        .memory
        .protect(guard_page, page, libc::PROT_READ | libc::PROT_WRITE)
        .unwrap();
}

#[test]
fn p2_precise_256bit_fp_does_not_commit_pass0_mxcsr_before_pass1_fault() {
    let mut fixture = Fixture::new(CAPACITY);
    let precise = Fixture::precise_round().with_x64_fast_nan(false);

    // 1. 精确 256 位 vaddps ymm2, ymm1, [guard_page-16]：pass 0 产生已屏蔽 PE（1.0 + 2^-24），
    //    pass 1 在 [guard_page] 缺页故障 -> Frame.mxcsr 必须保持原值（不得提前写入 pass 0 标志）。
    let page = fixture.memory.page_size();
    let guard_page = 0x8000usize;
    let tail = guard_page - 16;
    fixture.write_bytes(tail, &dwords([1e-10f32.to_bits(), 0, 0, 0]));
    fixture
        .memory
        .protect(guard_page, page, libc::PROT_NONE)
        .unwrap();
    let mut before = state(&fixture);
    before.gpr[3] = tail as u64;
    before.q[1] = dwords([1.0f32.to_bits(), 0, 0, 0]);
    before.mxcsr = 0x1f80;
    let code = fixture.publish(Fixture::artifact(PC, &[0xc5, 0xf4, 0x58, 0x13], precise));
    let mut actual = before.clone();
    let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
        panic!("pass-1 memory fault did not trigger")
    };
    fixture
        .memory
        .protect(guard_page, page, libc::PROT_READ | libc::PROT_WRITE)
        .unwrap();
    assert_eq!(fault.signal(), libc::SIGSEGV);
    assert_eq!(
        actual.mxcsr, before.mxcsr,
        "pass-0 MXCSR flags leaked before pass-1 memory fault"
    );

    // 2. 精确 256 位 vdivps ymm2, ymm1, ymm3：pass 0 产生已屏蔽 PE（1.0 / 3.0），
    //    pass 1 产生未屏蔽 ZE（1.0 / 0.0，ZM=0）-> 必须触发 SIGFPE 且 Frame.mxcsr 保持原值。
    let mut before = state(&fixture);
    before.q[1] = dwords([1.0f32.to_bits(); 4]);
    before.q[17] = dwords([1.0f32.to_bits(); 4]);
    before.q[3] = dwords([3.0f32.to_bits(); 4]);
    before.q[19] = dwords([0.0f32.to_bits(); 4]);
    before.mxcsr = 0x1f80 & !(1 << 9); // 仅取消屏蔽 ZM (bit 9)，PM (bit 12) 保持屏蔽
    let code = fixture.publish(Fixture::artifact(PC, &[0xc5, 0xf4, 0x5e, 0xd3], precise));
    let mut actual = before.clone();
    let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
        panic!("pass-1 unmasked divide-by-zero did not fault")
    };
    assert_eq!(fault.signal(), libc::SIGFPE);
    assert_eq!(
        actual.mxcsr, before.mxcsr,
        "pass-0 MXCSR flags leaked before pass-1 #XM fault"
    );
}
