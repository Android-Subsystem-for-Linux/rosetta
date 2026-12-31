//! AVX2 全部 8 条 VSIB Gather 指令（128/256、混合宽、上部位清零、xmm4/xmm12/无基址 disp32 与缺页续跑）。
use super::x64_fixture::Fixture;
use super::x64_simd::{CAPACITY, PC, SLOT, state};
use super::*;

fn pack_i32(v: [i32; 4]) -> [u8; 16] {
    core::array::from_fn(|i| v[i / 4].to_le_bytes()[i % 4])
}

fn pack_u32(v: [u32; 4]) -> [u8; 16] {
    core::array::from_fn(|i| v[i / 4].to_le_bytes()[i % 4])
}

fn pack_u64(v: [u64; 2]) -> [u8; 16] {
    core::array::from_fn(|i| v[i / 8].to_le_bytes()[i % 8])
}

fn encode_gather(
    wide_l: bool,
    vex_w: bool,
    opcode: u8,
    dst: u8,
    mask: u8,
    idx: u8,
    base: u8,
    scale_shift: u8,
) -> [u8; 6] {
    let r = u8::from(dst < 8);
    let x = u8::from(idx < 8);
    let b = u8::from(base < 8);
    let byte1 = (r << 7) | (x << 6) | (b << 5) | 0x02; // 0F38 map
    let byte2 = (u8::from(vex_w) << 7) | ((!mask & 0xf) << 3) | (u8::from(wide_l) << 2) | 1; // pp=66
    let modrm = ((dst & 7) << 3) | 4; // SIB follows
    let sib = (scale_shift << 6) | ((idx & 7) << 3) | (base & 7);
    [0xc4, byte1, byte2, opcode, modrm, sib]
}

fn seed_gather_table(fixture: &mut Fixture, base_addr: u64) {
    for i in -16i64..48 {
        let addr = (base_addr as i64 + i * 4) as usize;
        let val = (0x1000_0000_i64 + i * 0x1111) as u32;
        fixture.write_bytes(addr, &val.to_le_bytes());
    }
}

fn read32(fixture: &Fixture, base_addr: u64, off: i64) -> u32 {
    let addr = (base_addr as i64 + off) as usize;
    u32::from_le_bytes(fixture.bytes()[addr..addr + 4].try_into().unwrap())
}

fn read64(fixture: &Fixture, base_addr: u64, off: i64) -> u64 {
    let addr = (base_addr as i64 + off) as usize;
    u64::from_le_bytes(fixture.bytes()[addr..addr + 8].try_into().unwrap())
}

#[test]
fn gather_dword_index_variants_cover_negative_indices_and_masks() {
    let mut fixture = Fixture::new(CAPACITY);
    let base_addr = SLOT + 0x200;
    seed_gather_table(&mut fixture, base_addr);

    // 1. VGATHERDPS / VPGATHERDD 256-bit (idx=ymm4, mask=ymm2, dst=ymm1, scale=4)
    for opcode in [0x92u8, 0x90] {
        let mut before = state(&fixture);
        before.gpr[0] = base_addr;
        before.q[1] = pack_u32([0xaaaa_0000; 4]);
        before.q[17] = pack_u32([0xbbbb_0000; 4]);
        before.q[2] = pack_u32([0x8000_0000, 0, 0xffff_ffff, 0x7fff_ffff]);
        before.q[18] = pack_u32([0, 0x8000_0001, 0x8000_0000, 0]);
        before.q[4] = pack_i32([-4, 999999, 3, -999999]);
        before.q[20] = pack_i32([999999, -1, 7, -999999]);
        let bytes = encode_gather(true, false, opcode, 1, 2, 4, 0, 2);
        let code = fixture.code(PC, &bytes);
        let mut actual = before;
        assert_eq!(
            fixture.execute(&code, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(
            actual.q[1],
            pack_u32([
                read32(&fixture, base_addr, -16),
                0xaaaa_0000,
                read32(&fixture, base_addr, 12),
                0xaaaa_0000
            ])
        );
        assert_eq!(
            actual.q[17],
            pack_u32([
                0xbbbb_0000,
                read32(&fixture, base_addr, -4),
                read32(&fixture, base_addr, 28),
                0xbbbb_0000
            ])
        );
        assert_eq!(actual.q[2], [0; 16]);
        assert_eq!(actual.q[18], [0; 16]);
    }

    // 2. VGATHERDPD / VPGATHERDQ 256-bit (idx=xmm12, dst=ymm1, mask=ymm2, scale=8)
    for opcode in [0x92u8, 0x90] {
        let mut before = state(&fixture);
        before.gpr[0] = base_addr;
        before.q[1] = pack_u64([0x1111, 0x2222]);
        before.q[17] = pack_u64([0x3333, 0x4444]);
        before.q[2] = pack_u64([1 << 63, 0]);
        before.q[18] = pack_u64([1 << 63, 1 << 63]);
        before.q[12] = pack_i32([-2, 999999, 1, 4]);
        let bytes = encode_gather(true, true, opcode, 1, 2, 12, 0, 3);
        let code = fixture.code(PC, &bytes);
        let mut actual = before;
        assert_eq!(
            fixture.execute(&code, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(
            actual.q[1],
            pack_u64([read64(&fixture, base_addr, -16), 0x2222])
        );
        assert_eq!(
            actual.q[17],
            pack_u64([
                read64(&fixture, base_addr, 8),
                read64(&fixture, base_addr, 32)
            ])
        );
        assert_eq!(actual.q[2], [0; 16]);
        assert_eq!(actual.q[18], [0; 16]);
    }
}

#[test]
fn gather_qword_index_variants_zero_unused_lanes_and_upper_ymm() {
    let mut fixture = Fixture::new(CAPACITY);
    let base_addr = SLOT + 0x200;
    seed_gather_table(&mut fixture, base_addr);

    // 3. VGATHERQPS / VPGATHERQD 128-bit ([127:64] & [255:128] 清零) & 256-bit ([255:128] 清零)
    for opcode in [0x93u8, 0x91] {
        let mut before = state(&fixture);
        before.gpr[0] = base_addr;
        before.q[1] = pack_u32([0xaa, 0xbb, 0xcc, 0xdd]);
        before.q[17] = [0xee; 16];
        before.q[2] = pack_u32([0x8000_0000; 4]);
        before.q[18] = [0xff; 16];
        before.q[4] = pack_u64([(-2i64) as u64, 5]);
        before.q[20] = pack_u64([3, 6]);
        let code128 = fixture.code(PC, &encode_gather(false, false, opcode, 1, 2, 4, 0, 2));
        let mut actual = before.clone();
        assert_eq!(
            fixture.execute(&code128, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(
            actual.q[1],
            pack_u32([
                read32(&fixture, base_addr, -8),
                read32(&fixture, base_addr, 20),
                0,
                0
            ])
        );
        assert_eq!(
            (actual.q[17], actual.q[2], actual.q[18]),
            ([0; 16], [0; 16], [0; 16])
        );

        let code256 = fixture.code(PC, &encode_gather(true, false, opcode, 1, 2, 4, 0, 2));
        let mut actual = before;
        assert_eq!(
            fixture.execute(&code256, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(
            actual.q[1],
            pack_u32([
                read32(&fixture, base_addr, -8),
                read32(&fixture, base_addr, 20),
                read32(&fixture, base_addr, 12),
                read32(&fixture, base_addr, 24),
            ])
        );
        assert_eq!(actual.q[17], [0; 16]);
    }
}

#[test]
fn gather_qword_to_qword_variants_preserve_inactive_lanes() {
    let mut fixture = Fixture::new(CAPACITY);
    let base_addr = SLOT + 0x200;
    seed_gather_table(&mut fixture, base_addr);

    // 4. VGATHERQPD / VPGATHERQQ 256-bit (idx=ymm4, dst=ymm1, mask=ymm2, scale=8)
    for opcode in [0x93u8, 0x91] {
        let mut before = state(&fixture);
        before.gpr[0] = base_addr;
        before.q[2] = pack_u64([1 << 63, 1 << 63]);
        before.q[18] = pack_u64([0, 1 << 63]);
        before.q[4] = pack_u64([(-1i64) as u64, 2]);
        before.q[20] = pack_u64([999999, 3]);
        before.q[17] = pack_u64([0xdead_beef, 0]);
        let code = fixture.code(PC, &encode_gather(true, true, opcode, 1, 2, 4, 0, 3));
        let mut actual = before;
        assert_eq!(
            fixture.execute(&code, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(
            actual.q[1],
            pack_u64([
                read64(&fixture, base_addr, -8),
                read64(&fixture, base_addr, 16)
            ])
        );
        assert_eq!(
            actual.q[17],
            pack_u64([0xdead_beef, read64(&fixture, base_addr, 24)])
        );
        assert_eq!((actual.q[2], actual.q[18]), ([0; 16], [0; 16]));
    }
}

#[test]
fn gather_every_word_resumes_idempotently() {
    let bytes = encode_gather(true, false, 0x92, 1, 2, 4, 0, 2);
    Fixture::every_word_resumes(CAPACITY, PC, 0x4000, &bytes, |fixture, state| {
        let base_addr = SLOT + 0x200;
        seed_gather_table(fixture, base_addr);
        state.gpr[0] = base_addr;
        state.q[1] = pack_u32([0xaaaa; 4]);
        state.q[17] = pack_u32([0xbbbb; 4]);
        state.q[2] = pack_u32([0x8000_0000, 0, 0x8000_0000, 0]);
        state.q[18] = pack_u32([0, 0x8000_0000, 0x8000_0000, 0]);
        state.q[4] = pack_i32([-4, 0, 3, 0]);
        state.q[20] = pack_i32([0, -1, 7, 0]);
    });
}

#[test]
fn gather_fault_commits_completed_lanes_and_restarts_cleanly() {
    let mut fixture = Fixture::new(CAPACITY);
    let page_size = fixture.memory.page_size();
    let good_page = page_size * 2;
    let fault_page = page_size * 3;
    fixture.write_bytes(good_page, &0x1111_2222_u32.to_le_bytes());
    fixture.write_bytes(good_page + 4, &0x3333_4444_u32.to_le_bytes());
    fixture.write_bytes(fault_page, &0x5555_6666_u32.to_le_bytes());
    fixture.write_bytes(good_page + 8, &0x7777_8888_u32.to_le_bytes());

    // 取消 fault_page 读权限以触发 lane 2 缺页；lane 1 为非零低位屏蔽（0x0101_0101）且指向 fault_page。
    fixture
        .memory
        .protect(fault_page, page_size, libc::PROT_NONE)
        .unwrap();

    let bytes = encode_gather(false, false, 0x92, 1, 2, 4, 0, 0); // VGATHERDPS xmm1, [rax + xmm4*1], xmm2
    let code = fixture.code(PC, &bytes);
    let mut actual = state(&fixture);
    actual.gpr[0] = 0;
    actual.q[1] = pack_u32([0, 0xaaaa_1111, 0, 0]);
    actual.q[2] = pack_u32([0x8000_0000, 0x0101_0101, 0x8000_0000, 0x8000_0000]);
    actual.q[18] = [0xee; 16];
    actual.q[4] = pack_i32([
        good_page as i32,
        fault_page as i32,
        fault_page as i32,
        (good_page + 8) as i32,
    ]);

    let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
        panic!("gather lane 2 did not fault")
    };
    assert_eq!(fault.signal(), libc::SIGSEGV);
    assert_eq!(actual.pc, PC, "fault must point to gather PC for restart");
    // Lane 0 已提交、Lane 1 禁用保持原值，且两者 mask lane 与未用高半 mask（q[18]）均已清零；
    // Lane 2 & 3 mask 仍置位。
    assert_eq!(actual.q[1], pack_u32([0x1111_2222, 0xaaaa_1111, 0, 0]));
    assert_eq!(actual.q[2], pack_u32([0, 0, 0x8000_0000, 0x8000_0000]));
    assert_eq!(actual.q[18], [0; 16]);

    // 恢复 fault_page 权限并篡改 lane 0 内存，验证续跑直接跳过已完成的 lane 0/1！
    fixture
        .memory
        .protect(fault_page, page_size, libc::PROT_READ | libc::PROT_WRITE)
        .unwrap();
    fixture.write_bytes(good_page, &0xdead_beef_u32.to_le_bytes());
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(actual.pc, PC + bytes.len() as u64);
    assert_eq!(
        actual.q[1],
        pack_u32([0x1111_2222, 0xaaaa_1111, 0x5555_6666, 0x7777_8888])
    );
    assert_eq!((actual.q[2], actual.q[18]), ([0; 16], [0; 16]));
}

#[test]
fn gather_wide_fault_clears_prior_disabled_mask_lanes() {
    let mut fixture = Fixture::new(CAPACITY);
    let page_size = fixture.memory.page_size();
    let good_page = page_size * 2;
    let fault_page = page_size * 3;
    fixture.write_bytes(good_page, &0x1010_2020_u32.to_le_bytes());
    fixture.write_bytes(fault_page, &0x3030_4040_u32.to_le_bytes());
    fixture.write_bytes(good_page + 4, &0x5050_6060_u32.to_le_bytes());
    fixture
        .memory
        .protect(fault_page, page_size, libc::PROT_NONE)
        .unwrap();

    let bytes = encode_gather(true, false, 0x92, 1, 2, 4, 0, 0); // VGATHERDPS ymm1, [rax + ymm4*1], ymm2
    let code = fixture.code(PC, &bytes);
    let mut actual = state(&fixture);
    actual.gpr[0] = 0;
    actual.q[1] = pack_u32([0xaa00; 4]);
    actual.q[17] = pack_u32([0xbb00; 4]);
    actual.q[2] = pack_u32([0x8000_0000, 0x0101_0101, 0x0202_0202, 0x0303_0303]);
    actual.q[18] = pack_u32([0x0404_0404, 0x8000_0000, 0x8000_0000, 0x0505_0505]);
    actual.q[4] = pack_i32([good_page as i32, fault_page as i32, 0, 0]);
    actual.q[20] = pack_i32([
        fault_page as i32,
        fault_page as i32,
        (good_page + 4) as i32,
        fault_page as i32,
    ]);

    let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
        panic!("wide gather lane 5 did not fault")
    };
    assert_eq!(fault.signal(), libc::SIGSEGV);
    assert_eq!(actual.q[1], pack_u32([0x1010_2020, 0xaa00, 0xaa00, 0xaa00]));
    assert_eq!(actual.q[2], [0; 16]);
    assert_eq!(
        actual.q[18],
        pack_u32([0, 0x8000_0000, 0x8000_0000, 0x0505_0505])
    );

    fixture
        .memory
        .protect(fault_page, page_size, libc::PROT_READ | libc::PROT_WRITE)
        .unwrap();
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(
        actual.q[17],
        pack_u32([0xbb00, 0x3030_4040, 0x5050_6060, 0xbb00])
    );
    assert_eq!((actual.q[2], actual.q[18]), ([0; 16], [0; 16]));
}
