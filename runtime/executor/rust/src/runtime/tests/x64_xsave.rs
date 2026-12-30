//! 标准 XSAVE/XRSTOR 的完整映像、REX.W 和 XCR0 验证。
use super::x64_fixture::Fixture;
use super::x64_simd::{CAPACITY, PC, SLOT, finish, state};
use super::*;

fn execute(fixture: &mut Fixture, bytes: &[u8], before: &Frame) -> Frame {
    let code = fixture.code(PC, bytes);
    let mut actual = before.clone();
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    actual
}

#[test]
fn xsave_roundtrip_restores_all_xmm_registers_and_header() {
    for wide in [false, true] {
        let mut fixture = Fixture::new(CAPACITY);
        fixture.write_bytes(SLOT as usize, &[0; 1024]);
        let expected =
            core::array::from_fn(|index| core::array::from_fn(|lane| (index * 16 + lane) as u8));
        let mut before = state(&fixture);
        before.q = expected;
        before.gpr[0] = 3;
        before.gpr[2] = 0;
        before.gpr[3] = SLOT;
        let save = if wide {
            &[0x48, 0x0f, 0xae, 0x23][..]
        } else {
            &[0x0f, 0xae, 0x23][..]
        };
        let actual = execute(&mut fixture, save, &before);
        assert_eq!(actual, finish(&before, save.len()), "wide={wide}");
        assert_eq!(fixture.read(SLOT + 512), 3);
        assert_eq!(fixture.read(SLOT + 520), 0);
        for (index, expected) in expected.iter().enumerate().take(16) {
            assert_eq!(
                &fixture.bytes()
                    [SLOT as usize + 160 + index * 16..SLOT as usize + 176 + index * 16],
                expected,
                "xmm{index} wide={wide}"
            );
        }

        let mut poisoned = before.clone();
        poisoned.q = [[0xa5; 16]; 32];
        let restore = if wide {
            &[0x48, 0x0f, 0xae, 0x2b][..]
        } else {
            &[0x0f, 0xae, 0x2b][..]
        };
        let actual = execute(&mut fixture, restore, &poisoned);
        let mut expected_frame = finish(&poisoned, restore.len());
        expected_frame.q[..16].copy_from_slice(&expected[..16]);
        expected_frame.fpcr = Fixture::mxcsr_fpcr(poisoned.fpcr, poisoned.mxcsr);
        assert_eq!(actual, expected_frame, "wide={wide}");
    }
}

#[test]
fn xsave_ymm_roundtrip_and_missing_feature_initialization() {
    let mut fixture = Fixture::new(CAPACITY);
    fixture.write_bytes(SLOT as usize, &[0; 1024]);
    let expected =
        core::array::from_fn(|index| core::array::from_fn(|lane| (index * 16 + lane) as u8));
    let mut before = state(&fixture);
    before.q = expected;
    before.gpr[0] = 7;
    before.gpr[2] = 0;
    before.gpr[3] = SLOT;
    let actual = execute(&mut fixture, &[0x0f, 0xae, 0x23], &before);
    assert_eq!(actual, finish(&before, 3));
    assert_eq!(fixture.read(SLOT + 512), 7);
    for (index, expected) in expected[16..].iter().enumerate() {
        assert_eq!(
            &fixture.bytes()[SLOT as usize + 576 + index * 16..SLOT as usize + 592 + index * 16],
            expected,
            "ymm{index} high"
        );
    }

    let mut poisoned = before.clone();
    poisoned.q = [[0xa5; 16]; 32];
    let actual = execute(&mut fixture, &[0x0f, 0xae, 0x2b], &poisoned);
    let mut expected_frame = finish(&poisoned, 3);
    expected_frame.q = expected;
    expected_frame.fpcr = Fixture::mxcsr_fpcr(poisoned.fpcr, poisoned.mxcsr);
    assert_eq!(actual, expected_frame);

    fixture.write(SLOT + 512, 3);
    let actual = execute(&mut fixture, &[0x0f, 0xae, 0x2b], &poisoned);
    expected_frame.q[16..].fill([0; 16]);
    assert_eq!(actual, expected_frame);
}

#[test]
fn xgetbv_returns_only_supported_features_and_rejects_bad_ecx() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = state(&fixture);
    before.gpr[0] = u64::MAX;
    before.gpr[1] = 0;
    before.gpr[2] = u64::MAX;
    let actual = execute(&mut fixture, &[0x0f, 0x01, 0xd0], &before);
    let mut expected = finish(&before, 3);
    expected.gpr[0] = 7;
    expected.gpr[2] = 0;
    assert_eq!(actual, expected);

    before.gpr[1] = 1;
    let code = fixture.code(PC, &[0x0f, 0x01, 0xd0]);
    let mut actual = before.clone();
    let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
        panic!("XGETBV with ECX=1 did not fault")
    };
    assert_eq!(fault.signal(), libc::SIGSEGV);
}

#[test]
fn xsave_and_xrstor_mask_rfbm_with_xcr0_and_ignore_high_rax_rdx() {
    let mut fixture = Fixture::new(CAPACITY);
    fixture.write_bytes(SLOT as usize, &[0; 1024]);
    let expected =
        core::array::from_fn(|index| core::array::from_fn(|lane| (index * 13 + lane + 3) as u8));
    let mut before = state(&fixture);
    before.q = expected;
    // 标准用户态常用掩码 EDX:EAX = 0xFFFF_FFFF:0xFFFF_FFFF 且 RAX/RDX 高 32 位含非零脏值：
    // 必须按 XCR0(7) 截断且不触发 #GP，XSTATE_BV 仅置位 7。
    before.gpr[0] = 0xdead_beef_ffff_ffff;
    before.gpr[2] = 0xcafe_babe_ffff_ffff;
    before.gpr[3] = SLOT;

    let actual = execute(&mut fixture, &[0x0f, 0xae, 0x23], &before);
    assert_eq!(actual, finish(&before, 3));
    assert_eq!(fixture.read(SLOT + 512), 7);

    let mut poisoned = before.clone();
    poisoned.q = [[0xa5; 16]; 32];
    let actual = execute(&mut fixture, &[0x0f, 0xae, 0x2b], &poisoned);
    let mut expected_frame = finish(&poisoned, 3);
    expected_frame.q = expected;
    expected_frame.fpcr = Fixture::mxcsr_fpcr(poisoned.fpcr, poisoned.mxcsr);
    assert_eq!(actual, expected_frame);

    // 仅请求 SSE(2) 且 RAX 高 32 位非零：不得污染 XSTATE_BV。
    fixture.write_bytes(SLOT as usize, &[0; 1024]);
    let mut only_sse = before.clone();
    only_sse.gpr[0] = 0x1234_5678_0000_0002;
    only_sse.gpr[2] = 0xffff_ffff_ffff_ffff;
    let actual = execute(&mut fixture, &[0x0f, 0xae, 0x23], &only_sse);
    assert_eq!(actual, finish(&only_sse, 3));
    assert_eq!(fixture.read(SLOT + 512), 2);
}

#[test]
fn xsaveopt_xstate_bv_preservation_xgetbv_ecx32_and_disable_avx_ud() {
    let mut fixture = Fixture::new(CAPACITY);
    fixture.write_bytes(SLOT as usize, &[0; 1024]);
    // 预置 XSTATE_BV = 1（x87），再执行 XSAVEOPT 请求 RFBM = 2（仅 SSE）：须保留 bit 0 得 3。
    fixture.write(SLOT + 512, 1);
    let mut before = state(&fixture);
    before.gpr[0] = 2;
    before.gpr[2] = 0;
    before.gpr[3] = SLOT;
    // XSAVEOPT [rbx]: 0F AE 33；XSAVEOPT64 [rbx]: 48 0F AE 33
    for save in [&[0x0f, 0xae, 0x33][..], &[0x48, 0x0f, 0xae, 0x33][..]] {
        fixture.write(SLOT + 512, 1);
        let actual = execute(&mut fixture, save, &before);
        assert_eq!(actual, finish(&before, save.len()));
        assert_eq!(fixture.read(SLOT + 512), 3);
    }

    // XGETBV 只检查 32 位 ECX：RCX 高 32 位含脏值且低 32 位为 0 时必须成功返回 7:0。
    let mut dirty_rcx = state(&fixture);
    dirty_rcx.gpr[0] = u64::MAX;
    dirty_rcx.gpr[1] = 0xdead_beef_0000_0000;
    dirty_rcx.gpr[2] = u64::MAX;
    let actual = execute(&mut fixture, &[0x0f, 0x01, 0xd0], &dirty_rcx);
    let mut expected = finish(&dirty_rcx, 3);
    expected.gpr[0] = 7;
    expected.gpr[2] = 0;
    assert_eq!(actual, expected);

    // DISABLE_AVX 时 XGETBV / XSAVE / XSAVEOPT / XRSTOR 均须触发 UndefinedInstruction（SIGILL / ILL_ILLOPC）。
    let no_avx = target().with_x64_cpu_features(asl_abi_shim::EXECUTION_CPU_DISABLE_AVX);
    for bytes in [
        &[0x0f, 0x01, 0xd0][..], // xgetbv
        &[0x0f, 0xae, 0x23][..], // xsave [rbx]
        &[0x0f, 0xae, 0x33][..], // xsaveopt [rbx]
        &[0x0f, 0xae, 0x2b][..], // xrstor [rbx]
    ] {
        let code = fixture.publish(Fixture::artifact(PC, bytes, no_avx));
        let mut actual = before.clone();
        actual.gpr[1] = 0;
        let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
            panic!("DISABLE_AVX did not raise #UD for bytes={bytes:02x?}")
        };
        assert_eq!(fault.signal(), libc::SIGILL, "bytes={bytes:02x?}");
        assert_eq!(
            fault.code(),
            1,
            "ILL_ILLOPC expected for bytes={bytes:02x?}"
        );
        assert_eq!(actual.pc, PC, "bytes={bytes:02x?}");
    }
}
