//! FXSAVE/FXRSTOR的独立映像模型、异常与逐提交点恢复。
use super::x64_fixture::{Fixture, boundary::TrapConfig, encode::legacy};
use super::*;

const PC: u64 = 0x2003;
const SLOT: u64 = 0x4000;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 65536;

fn encoding(restore: bool, wide: bool) -> Vec<u8> {
    legacy(
        false,
        if wide { 8 } else { 4 },
        &[0x0f, 0xae],
        if restore { 0x0b } else { 0x03 },
    )
}

fn input(fixture: &Fixture) -> Frame {
    let mut state = fixture.state(PC, STACK);
    state.gpr[3] = SLOT;
    state.q = core::array::from_fn(|vector| {
        core::array::from_fn(|byte| (vector * 13 + byte * 7 + 1) as u8)
    });
    let tags = [0u64, 1, 2, 3, 0, 3, 1, 2];
    let full_tag = tags
        .into_iter()
        .enumerate()
        .fold(0u64, |value, (index, tag)| value | (tag << (index * 2)));
    state.x87_status = 0x037f | (0x8400 << 16) | (full_tag << 32) | (0x0d8b << 48);
    state.x87_selectors = 0x1b23 | (0x2b33 << 16);
    state.x87_ip = 0x1122_3344_5566_7788;
    state.x87_dp = 0x8877_6655_4433_2211;
    state.mxcsr = 0x1fa0;
    state.x87 = core::array::from_fn(|vector| {
        core::array::from_fn(|byte| (0xa0 + vector * 11 + byte) as u8)
    });
    state
}

fn put(image: &mut [u8], offset: usize, bytes: &[u8]) {
    image[offset..offset + bytes.len()].copy_from_slice(bytes);
}

fn saved_image(before: &Frame, wide: bool, mut image: [u8; 512]) -> [u8; 512] {
    put(&mut image, 0, &(before.x87_status as u32).to_le_bytes());
    put(
        &mut image,
        6,
        &((before.x87_status >> 48) as u16).to_le_bytes(),
    );
    let tag = (before.x87_status >> 32) as u16;
    let abridged = (0..8).fold(0u8, |value, index| {
        value | (u8::from(((tag >> (index * 2)) & 3) != 3) << index)
    });
    image[4] = abridged;
    for (pointer, selector, offset) in [
        (before.x87_ip, before.x87_selectors as u16, 8),
        (before.x87_dp, (before.x87_selectors >> 16) as u16, 16),
    ] {
        if wide {
            put(&mut image, offset, &pointer.to_le_bytes());
        } else {
            put(&mut image, offset, &(pointer as u32).to_le_bytes());
            put(&mut image, offset + 4, &selector.to_le_bytes());
        }
    }
    put(&mut image, 24, &(before.mxcsr as u32).to_le_bytes());
    put(&mut image, 28, &0xffff_u32.to_le_bytes());
    let top = ((before.x87_status >> 27) & 7) as usize;
    for index in 0..8 {
        let value = &before.x87[(top + index) & 7];
        put(&mut image, 32 + index * 16, &value[..10]);
    }
    for (index, value) in before.q[..16].iter().enumerate() {
        put(&mut image, 160 + index * 16, value);
    }
    image
}

fn restored_frame(before: &Frame, image: &[u8; 512], wide: bool, length: usize) -> Frame {
    let mut after = before.clone();
    after.pc += length as u64;
    after.mxcsr = u64::from(u32::from_le_bytes(image[24..28].try_into().unwrap()));
    after.fpcr = Fixture::mxcsr_fpcr(before.fpcr, after.mxcsr);
    let mut full_tag = 0u64;
    for index in 0..8 {
        if image[4] & (1 << index) == 0 {
            full_tag |= 3u64 << (index * 2);
        }
    }
    after.x87_status = u64::from(u32::from_le_bytes(image[0..4].try_into().unwrap()))
        | (full_tag << 32)
        | (u64::from(u16::from_le_bytes(image[6..8].try_into().unwrap())) << 48);
    for (destination, offset) in [(&mut after.x87_ip, 8), (&mut after.x87_dp, 16)] {
        *destination = if wide {
            u64::from_le_bytes(image[offset..offset + 8].try_into().unwrap())
        } else {
            u64::from(u32::from_le_bytes(
                image[offset..offset + 4].try_into().unwrap(),
            ))
        };
    }
    if !wide {
        after.x87_selectors = u64::from(u16::from_le_bytes(image[12..14].try_into().unwrap()))
            | (u64::from(u16::from_le_bytes(image[20..22].try_into().unwrap())) << 16);
    }
    let top = ((after.x87_status >> 27) & 7) as usize;
    for index in 0..8 {
        after.x87[(top + index) & 7].copy_from_slice(&image[32 + index * 16..48 + index * 16]);
    }
    for (index, value) in after.q[..16].iter_mut().enumerate() {
        value.copy_from_slice(&image[160 + index * 16..176 + index * 16]);
    }
    after
}

#[test]
fn fxsave_writes_both_formats_without_touching_software_or_reserved_bytes() {
    for wide in [false, true] {
        let mut fixture = Fixture::new(CAPACITY);
        let bytes = encoding(false, wide);
        let code = fixture.code(PC, &bytes);
        let initial = [0xcc; 512];
        fixture.write_bytes(SLOT as usize, &initial);
        let before = input(&fixture);
        let expected = saved_image(&before, wide, initial);
        let mut actual = before.clone();
        assert_eq!(
            fixture.execute(&code, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        let mut after = before;
        after.pc += bytes.len() as u64;
        assert_eq!(actual, after);
        assert_eq!(
            &fixture.bytes()[SLOT as usize..SLOT as usize + 512],
            &expected
        );
        assert_eq!(&expected[464..512], &[0xcc; 48]);
    }
}

#[test]
fn fxrstor_restores_both_formats_and_ignores_the_software_tail() {
    for wide in [false, true] {
        let mut fixture = Fixture::new(CAPACITY);
        let source = input(&fixture);
        let mut image = saved_image(&source, wide, [0; 512]);
        image[464..512].fill(0xa5);
        fixture.write_bytes(SLOT as usize, &image);
        let bytes = encoding(true, wide);
        let code = fixture.code(PC, &bytes);
        let mut before = fixture.state(PC, STACK);
        before.gpr[3] = SLOT;
        let expected = restored_frame(&before, &image, wide, bytes.len());
        let mut actual = before;
        assert_eq!(
            fixture.execute(&code, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(actual, expected);
        assert_eq!(&fixture.bytes()[SLOT as usize..SLOT as usize + 512], &image);
    }
}

#[test]
fn fxrstor_rejects_reserved_mxcsr_and_fx_rejects_misalignment_atomically() {
    for wide in [false, true] {
        // bit 6（DAZ）在 SSE2/x86-64 上有效（MXCSR_MASK = 0xffff），FXRSTOR 须接受 0x9fc0。
        {
            let mut fixture = Fixture::new(CAPACITY);
            let mut source = input(&fixture);
            source.mxcsr = 0x9fc0;
            let image = saved_image(&source, wide, [0; 512]);
            fixture.write_bytes(SLOT as usize, &image);
            let bytes = encoding(true, wide);
            let code = fixture.code(PC, &bytes);
            let before = input(&fixture);
            let expected = restored_frame(&before, &image, wide, bytes.len());
            let mut actual = before;
            assert_eq!(
                fixture.execute(&code, &mut actual),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_eq!(actual, expected);
        }
        for bit in [16, 31] {
            let mut fixture = Fixture::new(CAPACITY);
            let source = input(&fixture);
            let mut image = saved_image(&source, wide, [0; 512]);
            let mxcsr = u32::from_le_bytes(image[24..28].try_into().unwrap()) | (1 << bit);
            put(&mut image, 24, &mxcsr.to_le_bytes());
            fixture.write_bytes(SLOT as usize, &image);
            let bytes = encoding(true, wide);
            let code = fixture.code(PC, &bytes);
            let before = input(&fixture);
            let mut actual = before.clone();
            let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
                panic!("reserved MXCSR bit {bit} did not fault")
            };
            assert_eq!(
                (fault.signal(), fault.code()),
                (libc::SIGSEGV, libc::SI_KERNEL)
            );
            let mut expected = before;
            expected.exit = ExitKind::X64GeneralProtection.encode(bytes.len() as u8);
            assert_eq!(actual, expected);
        }
        for restore in [false, true] {
            let mut fixture = Fixture::new(CAPACITY);
            let bytes = encoding(restore, wide);
            let code = fixture.code(PC, &bytes);
            let mut before = input(&fixture);
            before.gpr[3] += 1;
            let mut actual = before.clone();
            let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
                panic!("misaligned FX image did not fault")
            };
            assert_eq!(
                (fault.signal(), fault.code()),
                (libc::SIGSEGV, libc::SI_KERNEL)
            );
            let mut expected = before;
            expected.exit = ExitKind::X64GeneralProtection.encode(bytes.len() as u8);
            assert_eq!(actual, expected);
        }
    }
}

#[test]
fn every_fx_trap_has_only_old_or_new_architectural_values() {
    let mut fixture = Fixture::new(CAPACITY);
    for restore in [false, true] {
        for wide in [false, true] {
            let bytes = encoding(restore, wide);
            let artifact = Fixture::artifact(PC, &bytes, target());
            let label = format!("FX trap restore={restore} wide={wide}");
            fixture.for_each_trap_word(
                &artifact,
                TrapConfig::new(&label).capture_trapped(),
                |fixture| {
                    let before = input(fixture);
                    let image = saved_image(&before, wide, [0xcc; 512]);
                    fixture.write_bytes(SLOT as usize, &image);
                    let after = if restore {
                        restored_frame(&before, &image, wide, bytes.len())
                    } else {
                        let mut after = before.clone();
                        after.pc += bytes.len() as u64;
                        after
                    };
                    (before.clone(), (before, after))
                },
                |_, _, actual, (before, after)| check_trap_state(&before, &after, &actual),
                |_, _, actual, (_, after)| assert_eq!(actual, after),
            );
        }
    }
}

fn check_trap_state(before: &Frame, after: &Frame, actual: &Frame) {
    assert!(actual.pc == before.pc || actual.pc == after.pc);
    for index in 0..16 {
        assert!(actual.q[index] == before.q[index] || actual.q[index] == after.q[index]);
    }
    for index in 0..8 {
        assert!(actual.x87[index] == before.x87[index] || actual.x87[index] == after.x87[index]);
    }
    assert!(actual.x87_status == before.x87_status || actual.x87_status == after.x87_status);
    assert!(actual.x87_ip == before.x87_ip || actual.x87_ip == after.x87_ip);
    assert!(actual.x87_dp == before.x87_dp || actual.x87_dp == after.x87_dp);
    assert!(actual.mxcsr == before.mxcsr || actual.mxcsr == after.mxcsr);
    assert!(actual.fpcr == before.fpcr || actual.fpcr == after.fpcr);
    for (old, new, current) in [
        (
            before.x87_selectors as u16,
            after.x87_selectors as u16,
            actual.x87_selectors as u16,
        ),
        (
            (before.x87_selectors >> 16) as u16,
            (after.x87_selectors >> 16) as u16,
            (actual.x87_selectors >> 16) as u16,
        ),
    ] {
        assert!(current == old || current == new);
    }
    let mut remaining = actual.clone();
    remaining.pc = before.pc;
    remaining.exit = before.exit;
    remaining.q = before.q;
    remaining.x87 = before.x87;
    remaining.x87_status = before.x87_status;
    remaining.x87_selectors = before.x87_selectors;
    remaining.x87_ip = before.x87_ip;
    remaining.x87_dp = before.x87_dp;
    remaining.mxcsr = before.mxcsr;
    remaining.fpcr = before.fpcr;
    assert_eq!(&remaining, before);
}

#[test]
fn fxsave_and_fxrstor_rotate_x87_slots_by_nonzero_top_and_clear_old_fds() {
    for wide in [false, true] {
        let mut fixture = Fixture::new(CAPACITY);
        let mut before = input(&fixture);
        // 设非零 TOP = 5：FXSAVE 槽 0..7 必须保存物理 R[5], R[6], R[7], R[0]..R[4]。
        before.x87_status = (before.x87_status & !0x3800_0000) | (5 << 27);
        let initial = [0xcc; 512];
        fixture.write_bytes(SLOT as usize, &initial);
        let save_bytes = encoding(false, wide);
        let save_code = fixture.code(PC, &save_bytes);
        let mut actual = before.clone();
        assert_eq!(
            fixture.execute(&save_code, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        let expected_image = saved_image(&before, wide, initial);
        assert_eq!(
            &fixture.bytes()[SLOT as usize..SLOT as usize + 512],
            &expected_image,
            "wide={wide}"
        );
        // 确认槽 0 确实是物理 R[5]，而非 R[0]。
        assert_eq!(
            &fixture.bytes()[SLOT as usize + 32..SLOT as usize + 42],
            &before.x87[5][..10],
            "ST(0) must map to physical R[5]"
        );

        // 恢复时先写入更大的旧 FDS(0x2b33)，验证新 FDS(0x0011) 会清除旧位而非按位或残留。
        let mut image = expected_image;
        if !wide {
            put(&mut image, 20, &0x0011_u16.to_le_bytes());
            fixture.write_bytes(SLOT as usize, &image);
        }
        let restore_bytes = encoding(true, wide);
        let restore_code = fixture.code(PC, &restore_bytes);
        let mut target_frame = fixture.state(PC, STACK);
        target_frame.gpr[3] = SLOT;
        target_frame.x87_selectors = 0x1b23 | (0x2b33 << 16);
        let expected_restored = restored_frame(&target_frame, &image, wide, restore_bytes.len());
        let mut restored = target_frame;
        assert_eq!(
            fixture.execute(&restore_code, &mut restored),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(restored, expected_restored, "wide={wide}");
        assert_eq!(restored.x87[5][..10], before.x87[5][..10]);
        if !wide {
            assert_eq!((restored.x87_selectors >> 16) as u16, 0x0011);
        }
    }

    // 同样验证 legacy FLDENV 覆盖旧 FDS 时清除旧高 16 位。
    let mut fixture = Fixture::new(CAPACITY);
    let mut env = [0u8; 28];
    env[0..2].copy_from_slice(&0x037f_u16.to_le_bytes());
    env[8..10].copy_from_slice(&0xffff_u16.to_le_bytes());
    env[16..18].copy_from_slice(&0x0022_u16.to_le_bytes());
    env[24..26].copy_from_slice(&0x0011_u16.to_le_bytes());
    fixture.write_bytes(SLOT as usize, &env);
    let mut before = input(&fixture);
    before.x87_selectors = 0xffff | (0xffff << 16);
    let code = fixture.code(PC, &[0xd9, 0x23]); // fldenv [rbx]
    let mut actual = before;
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(actual.x87_selectors, 0x0022 | (0x0011 << 16));
}

#[test]
fn fxrstor_fault_mid_restore_preserves_live_xmm_from_earlier_instruction_in_block() {
    let mut fixture = Fixture::new(CAPACITY);
    let source = input(&fixture);
    let image = saved_image(&source, false, [0; 512]);
    // 把 FXRSTOR 映像放在页尾，使前几个字段/xmm0..xmm7 可读而后续 xmm 跨入 PROT_NONE 故障页。
    let page = fixture.memory.page_size();
    let guard_page = 0x8000usize;
    let base = (guard_page - 256) as u64;
    fixture.write_bytes(base as usize, &image[..256]);
    fixture
        .memory
        .protect(guard_page, page, libc::PROT_NONE)
        .unwrap();
    // 块内先执行 paddd xmm12, xmm13 改写硬件 v12（Frame.q[12] 保持旧入口值），随后 fxrstor [rbx] 在 xmm10+ 故障。
    let bytes = [
        0x66, 0x45, 0x0f, 0xfe, 0xe5, // paddd xmm12, xmm13
        0x0f, 0xae, 0x0b, // fxrstor [rbx]
    ];
    let code = fixture.code(PC, &bytes);
    let mut before = input(&fixture);
    before.gpr[3] = base;
    before.q[12] = [1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 4, 0, 0, 0];
    before.q[13] = [10, 0, 0, 0, 20, 0, 0, 0, 30, 0, 0, 0, 40, 0, 0, 0];
    let expected_xmm12 = [11, 0, 0, 0, 22, 0, 0, 0, 33, 0, 0, 0, 44, 0, 0, 0];
    let mut actual = before;
    let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
        panic!("cross-page FXRSTOR did not fault")
    };
    fixture
        .memory
        .protect(guard_page, page, libc::PROT_READ | libc::PROT_WRITE)
        .unwrap();
    assert_eq!(fault.signal(), libc::SIGSEGV);
    assert_eq!(actual.pc, PC + 5);
    assert_eq!(
        actual.q[12], expected_xmm12,
        "live xmm12 modified before FXRSTOR must not be clobbered by stale Frame.q[12]"
    );
}
