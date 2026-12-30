//! 模块 B.2 与 AVX 1.0 补漏指令 QEMU AArch64 执行验证：
//! CLFLUSH/CLFLUSHOPT、PREFETCHW、MOVNTI、RSQRT*/RCPSS、INSERTPS/EXTRACTPS、
//! DPPD、256-bit VDPPS、MPSADBW/VMPSADBW、PHMINPOSUW、VLDMXCSR/VSTMXCSR、VPCMP*STRM。
use super::x64_fixture::{Fixture, native_fp as native};
use super::x64_simd::{CAPACITY, PC, SLOT, finish, state};
use super::*;

fn pack_u32(w: [u32; 4]) -> [u8; 16] {
    core::array::from_fn(|i| w[i / 4].to_le_bytes()[i % 4])
}

fn pack_f32(w: [f32; 4]) -> [u8; 16] {
    pack_u32(w.map(f32::to_bits))
}

fn pack_f64(w: [f64; 2]) -> [u8; 16] {
    core::array::from_fn(|i| w[i / 8].to_bits().to_le_bytes()[i % 8])
}

fn run(fixture: &mut Fixture, bytes: &[u8], before: &Frame) -> Frame {
    let code = fixture.code(PC, bytes);
    let mut actual = before.clone();
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough),
        "bytes={bytes:02x?}"
    );
    actual
}

#[test]
fn clflush_clflushopt_prefetchw_movnti_and_vmxcsr_execute_architecturally() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = state(&fixture);
    before.gpr[3] = SLOT;
    before.gpr[0] = 0x1122_3344_5566_7788;

    // CLFLUSH [rbx] (0F AE 3B), CLFLUSHOPT [rbx] (66 0F AE 3B), PREFETCHW [rbx] (0F 0D 0B)
    for bytes in [
        &[0x0f, 0xae, 0x3b][..],
        &[0x66, 0x0f, 0xae, 0x3b][..],
        &[0x0f, 0x0d, 0x0b][..],
    ] {
        let actual = run(&mut fixture, bytes, &before);
        assert_eq!(actual, finish(&before, bytes.len()), "bytes={bytes:02x?}");
    }

    // CLFLUSHOPT 在只读页上必须成功（验证使用 DC CVAU 而非写权限要求的 DC CIVAC）。
    let page_size = fixture.memory.page_size();
    let page = (SLOT as usize) & !(page_size - 1);
    fixture
        .memory
        .protect(page, page_size, libc::PROT_READ)
        .unwrap();
    let actual_ro = run(&mut fixture, &[0x66, 0x0f, 0xae, 0x3b], &before);
    fixture
        .memory
        .protect(page, page_size, libc::PROT_READ | libc::PROT_WRITE)
        .unwrap();
    assert_eq!(actual_ro, finish(&before, 4));

    // MOVNTI [rbx], eax (0F C3 03) & MOVNTI [rbx], rax (48 0F C3 03)
    fixture.write_bytes(SLOT as usize, &[0xff; 8]);
    let actual = run(&mut fixture, &[0x0f, 0xc3, 0x03], &before);
    assert_eq!(actual, finish(&before, 3));
    assert_eq!(fixture.read(SLOT), 0xffff_ffff_5566_7788);
    let actual = run(&mut fixture, &[0x48, 0x0f, 0xc3, 0x03], &before);
    assert_eq!(actual, finish(&before, 4));
    assert_eq!(fixture.read(SLOT), 0x1122_3344_5566_7788);

    // VSTMXCSR [rbx] (C5 F8 AE 1B) & VLDMXCSR [rbx] (C5 F8 AE 13)
    let mut mx = before.clone();
    mx.mxcsr = 0x3f80;
    let actual = run(&mut fixture, &[0xc5, 0xf8, 0xae, 0x1b], &mx);
    assert_eq!(actual, finish(&mx, 4));
    assert_eq!(fixture.read(SLOT) as u32, 0x3f80);
    fixture.write_bytes(SLOT as usize, &0x5f80_u32.to_le_bytes());
    let actual = run(&mut fixture, &[0xc5, 0xf8, 0xae, 0x13], &mx);
    assert_eq!(actual.mxcsr, 0x5f80);

    // LDDQU xmm2, [rbx+1] (F2 0F F0 53 01) & 256-bit VLDDQU ymm2, [rbx+1] (C5 FF F0 53 01)
    let payload: [u8; 32] = core::array::from_fn(|i| (i as u8).wrapping_mul(9).wrapping_add(1));
    fixture.write_bytes((SLOT + 1) as usize, &payload);
    let mut ldd = before.clone();
    ldd.q[18] = [0xee; 16];
    let actual = run(&mut fixture, &[0xf2, 0x0f, 0xf0, 0x53, 0x01], &ldd);
    assert_eq!(actual.q[2], payload[..16]);
    assert_eq!(actual.q[18], [0xee; 16]);
    let actual = run(&mut fixture, &[0xc5, 0xff, 0xf0, 0x53, 0x01], &ldd);
    assert_eq!(actual.q[2], payload[..16]);
    assert_eq!(actual.q[18], payload[16..]);
}

#[test]
fn rsqrt_and_rcpss_preserve_fp_status_and_handle_specials() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = state(&fixture);
    let inputs = [0.0_f32, -0.0, 4.0, -1.0];
    before.q[1] = pack_f32(inputs);
    before.q[2] = pack_f32([10.0, 20.0, 30.0, 40.0]);
    before.q[18] = [0xaa; 16];
    before.fpcr = 0x03c0_0000;
    before.fpsr = 0x0800_009f;
    before.mxcsr = 0x1f80;

    // RSQRTPS xmm2, xmm1: 0F 52 D1
    let actual = run(&mut fixture, &[0x0f, 0x52, 0xd1], &before);
    let out: [u32; 4] = core::array::from_fn(|i| {
        u32::from_le_bytes(actual.q[2][i * 4..i * 4 + 4].try_into().unwrap())
    });
    assert_eq!(
        out,
        [0x7f80_0000, 0xff80_0000, 0.5_f32.to_bits(), 0xffc0_0000]
    );
    assert_eq!(
        (actual.fpcr, actual.fpsr, actual.mxcsr),
        (before.fpcr, before.fpsr, before.mxcsr)
    );

    // VRSQRTSS xmm2, xmm2, xmm1: C5 EA 52 D1 (lane 0 = +Inf, lanes 1..3 preserved, ymm high zeroed)
    let actual = run(&mut fixture, &[0xc5, 0xea, 0x52, 0xd1], &before);
    assert_eq!(
        actual.q[2],
        pack_u32([
            0x7f80_0000,
            20.0_f32.to_bits(),
            30.0_f32.to_bits(),
            40.0_f32.to_bits()
        ])
    );
    assert_eq!(actual.q[18], [0; 16]);
    assert_eq!(
        (actual.fpcr, actual.fpsr, actual.mxcsr),
        (before.fpcr, before.fpsr, before.mxcsr)
    );

    // RCPSS xmm2, xmm1 (F3 0F 53 D1) with xmm1[0] = 4.0 -> 0.25
    before.q[1] = pack_f32([4.0, -2.0, 0.0, 1.0]);
    let actual = run(&mut fixture, &[0xf3, 0x0f, 0x53, 0xd1], &before);
    assert_eq!(actual.q[2], pack_f32([0.25, 20.0, 30.0, 40.0]));
    assert_eq!(
        (actual.fpcr, actual.fpsr, actual.mxcsr),
        (before.fpcr, before.fpsr, before.mxcsr)
    );

    // Legacy F2 HSUBPS (F2 0F 7D D1) & ADDSUBPS (F2 0F D0 D1)
    let actual = run(&mut fixture, &[0xf2, 0x0f, 0xd0, 0xd1], &before);
    assert_eq!(actual.q[2], pack_f32([6.0, 18.0, 30.0, 41.0]));
}

#[test]
fn insertps_extractps_dppd_and_wide_vdpps_match_intel_semantics() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = state(&fixture);
    before.q[1] = pack_f32([1.0, 2.0, 3.0, 4.0]);
    before.q[2] = pack_f32([10.0, 20.0, 30.0, 40.0]);
    before.q[3] = pack_f32([5.0, 6.0, 7.0, 8.0]);
    before.q[18] = [0xbb; 16];

    // INSERTPS xmm2, xmm1, 0x95 (count_s=2 -> 3.0, count_d=1, zmask=0b0101 zero lanes 0 & 2)
    let actual = run(&mut fixture, &[0x66, 0x0f, 0x3a, 0x21, 0xd1, 0x95], &before);
    assert_eq!(actual.q[2], pack_f32([0.0, 3.0, 0.0, 40.0]));

    // VINSERTPS xmm2, xmm1, [rbx+1], 0xD2 (mem ignores count_s=3, inserts into lane 1, zmask=0b0010 zeroes lane 1!)
    before.gpr[3] = SLOT + 1;
    fixture.write_bytes((SLOT + 1) as usize, &99.0_f32.to_le_bytes());
    let actual = run(&mut fixture, &[0xc4, 0xe3, 0x71, 0x21, 0x13, 0xd0], &before);
    assert_eq!(actual.q[2], pack_f32([1.0, 99.0, 3.0, 4.0]));
    assert_eq!(actual.q[18], [0; 16]);

    // EXTRACTPS r64, xmm1, 2 (66 48 0F 3A 17 C8 02): zero-extends upper 32 bits of RAX!
    before.gpr[0] = u64::MAX;
    let actual = run(
        &mut fixture,
        &[0x66, 0x48, 0x0f, 0x3a, 0x17, 0xc8, 0x02],
        &before,
    );
    assert_eq!(actual.gpr[0], u64::from(3.0_f32.to_bits()));
    // VEXTRACTPS [rbx+1], xmm1, 3 (C4 E3 79 17 0B 03): unaligned m32 store
    let actual = run(&mut fixture, &[0xc4, 0xe3, 0x79, 0x17, 0x0b, 0x03], &before);
    assert_eq!(actual.pc, PC + 6);
    assert_eq!(
        &fixture.bytes()[(SLOT + 1) as usize..(SLOT + 5) as usize],
        &4.0_f32.to_le_bytes()
    );

    // DPPD xmm2, xmm1, 0x32 (both lanes multiply-add, output only to lane 1)
    before.q[2] = pack_f64([2.0, 3.0]);
    before.q[1] = pack_f64([5.0, 7.0]);
    let actual = run(&mut fixture, &[0x66, 0x0f, 0x3a, 0x41, 0xd1, 0x32], &before);
    assert_eq!(actual.q[2], pack_f64([0.0, 31.0]));

    // 256-bit VDPPS ymm2, ymm1, ymm3, 0xf1 (C4 E3 75 40 D3 F1) + 跨半部 MXCSR PE 累计。
    before.q[1] = pack_f32([1.0, 2.0, 3.0, 4.0]);
    before.q[17] = pack_f32([f32::from_bits(0x3fbe_147b), 0.0, 0.0, 0.0]);
    before.q[3] = pack_f32([1.0, 1.0, 1.0, 1.0]);
    before.q[19] = pack_f32([f32::from_bits(0x3fbe_147b), 0.0, 0.0, 0.0]);
    before.mxcsr = 0x1f80;
    let actual = run(&mut fixture, &[0xc4, 0xe3, 0x75, 0x40, 0xd3, 0xf1], &before);
    assert_eq!(actual.q[2], pack_f32([10.0, 0.0, 0.0, 0.0]));
    assert_ne!(actual.mxcsr & 0x20, 0, "upper-half PE must be committed");
    let _ = native(actual);
}

#[test]
fn mpsadbw_vmpsadbw_phminposuw_and_vpcmpistrm_match_reference() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = state(&fixture);
    let a_lo: [u8; 16] = core::array::from_fn(|i| (i as u8).wrapping_mul(11).wrapping_add(3));
    let b_lo: [u8; 16] = core::array::from_fn(|i| (i as u8).wrapping_mul(7).wrapping_add(1));
    let a_hi: [u8; 16] = core::array::from_fn(|i| (i as u8).wrapping_mul(5).wrapping_add(20));
    let b_hi: [u8; 16] = core::array::from_fn(|i| (i as u8).wrapping_mul(13).wrapping_add(9));
    before.q[1] = a_lo;
    before.q[17] = a_hi;
    before.q[3] = b_lo;
    before.q[19] = b_hi;

    let mpsad_ref = |a: [u8; 16], b: [u8; 16], ctrl: u8| -> [u8; 16] {
        let a_off = usize::from((ctrl >> 2) & 1) * 4;
        let b_off = usize::from(ctrl & 3) * 4;
        let mut out = [0u8; 16];
        for i in 0..8 {
            let sum: u16 = (0..4)
                .map(|k| a[a_off + i + k].abs_diff(b[b_off + k]) as u16)
                .sum();
            out[i * 2..i * 2 + 2].copy_from_slice(&sum.to_le_bytes());
        }
        out
    };
    // 256-bit VMPSADBW ymm2, ymm1, ymm3, 0x35 (lo ctrl = 5, hi ctrl = 6)
    let actual = run(&mut fixture, &[0xc4, 0xe3, 0x75, 0x42, 0xd3, 0x35], &before);
    assert_eq!(actual.q[2], mpsad_ref(a_lo, b_lo, 5));
    assert_eq!(actual.q[18], mpsad_ref(a_hi, b_hi, 6));

    // PHMINPOSUW xmm2, xmm1 (66 0F 38 41 D1): tie-break must pick lowest index (2, not 5).
    let words: [u16; 8] = [500, 100, 42, 65535, 99, 42, 43, 0xffff];
    before.q[1] = core::array::from_fn(|i| words[i / 2].to_le_bytes()[i % 2]);
    let actual = run(&mut fixture, &[0x66, 0x0f, 0x38, 0x41, 0xd1], &before);
    let mut expected = [0u8; 16];
    expected[0..2].copy_from_slice(&42u16.to_le_bytes());
    expected[2..4].copy_from_slice(&2u16.to_le_bytes());
    assert_eq!(actual.q[2], expected);

    // VPCMPISTRM xmm0, xmm1, 0x00 (C4 E3 79 62 C1 00) zeroes YMM0[255:128].
    before.q[0] = *b"hello world\0    ";
    before.q[1] = *b"lo\0             ";
    before.q[16] = [0xee; 16];
    let actual = run(&mut fixture, &[0xc4, 0xe3, 0x79, 0x62, 0xc1, 0x00], &before);
    assert_eq!(actual.q[16], [0; 16]);
}
