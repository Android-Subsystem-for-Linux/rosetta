//! MMX 的共享 x87 槽、64 位内存、PACK 与 EMMS 验证。
use super::x64_fixture::Fixture;
use super::x64_simd::{CAPACITY, PC, SLOT, finish, state};
use super::*;

fn set_mm(frame: &mut Frame, index: usize, value: u64) {
    frame.x87[index].fill(0);
    frame.x87[index][..8].copy_from_slice(&value.to_le_bytes());
    frame.x87[index][8..10].copy_from_slice(&0xffff_u16.to_le_bytes());
}

fn execute(fixture: &mut Fixture, bytes: &[u8], before: &Frame) -> Frame {
    let code = fixture.code(PC, bytes);
    let mut actual = before.clone();
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    actual
}

fn after(before: &Frame, length: usize, empty: bool) -> Frame {
    let mut result = finish(before, length);
    if empty {
        result.x87_status |= 0xffff_u64 << 32;
    } else {
        result.x87_status &= !((0xffff_u64 << 32) | 0x3800_0000);
    }
    result
}

fn shuffle_model(left: u64, right: u64) -> u64 {
    let left = left.to_le_bytes();
    let right = right.to_le_bytes();
    let result = core::array::from_fn(|index| {
        if right[index] & 0x80 != 0 {
            0
        } else {
            left[usize::from(right[index] & 7)]
        }
    });
    u64::from_le_bytes(result)
}

#[test]
fn pshufb_uses_only_eight_byte_operands_and_shared_tags() {
    let left = 0x1234_5678_abcd_ef00;
    let right = 0x8182_8889_7172_7879;
    for memory in [false, true] {
        let mut fixture = Fixture::new(CAPACITY);
        let mut before = state(&fixture);
        before.x87_status |= (0xffff_u64 << 32) | 0x3800_0000;
        set_mm(&mut before, 0, left);
        set_mm(&mut before, 1, right);
        let bytes = if memory {
            before.gpr[3] = SLOT + 1;
            fixture.write_bytes((SLOT + 1) as usize, &right.to_le_bytes());
            vec![0x0f, 0x38, 0x00, 0x03]
        } else {
            vec![0x0f, 0x38, 0x00, 0xc1]
        };
        let actual = execute(&mut fixture, &bytes, &before);
        let mut expected = after(&before, bytes.len(), false);
        set_mm(&mut expected, 0, shuffle_model(left, right));
        assert_eq!(actual, expected, "memory={memory}");
    }
}

#[test]
fn pack_combines_both_mmx_inputs_before_narrowing() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = state(&fixture);
    before.x87_status |= 0xffff_u64 << 32;
    set_mm(&mut before, 0, 0x0000_0002_0000_0001);
    set_mm(&mut before, 1, 0x0000_0004_0000_0003);
    let actual = execute(&mut fixture, &[0x0f, 0x6b, 0xc1], &before);
    let mut expected = after(&before, 3, false);
    set_mm(&mut expected, 0, 0x0004_0003_0002_0001);
    assert_eq!(actual, expected);
}

#[test]
fn register_moves_zero_extend_and_emms_empties_every_slot() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = state(&fixture);
    before.gpr[0] = 0x1122_3344_5566_7788;
    before.x87_status |= (0xffff_u64 << 32) | 0x3800_0000;
    let actual = execute(&mut fixture, &[0x0f, 0x6e, 0xc0], &before);
    let mut expected = after(&before, 3, false);
    set_mm(&mut expected, 0, 0x5566_7788);
    assert_eq!(actual, expected);

    let mut before = state(&fixture);
    set_mm(&mut before, 1, 0x1122_3344_5566_7788);
    let actual = execute(&mut fixture, &[0x0f, 0x7e, 0xc8], &before);
    let mut expected = after(&before, 3, false);
    expected.gpr[0] = 0x5566_7788;
    assert_eq!(actual, expected);

    let mut before = state(&fixture);
    set_mm(&mut before, 1, 0x0102_0304_0506_0708);
    let actual = execute(&mut fixture, &[0x48, 0x0f, 0x7e, 0xc8], &before);
    let mut expected = after(&before, 4, false);
    expected.gpr[0] = 0x0102_0304_0506_0708;
    assert_eq!(actual, expected);

    let mut before = state(&fixture);
    before.x87_status &= !(0xffff_u64 << 32);
    for index in 0..8 {
        set_mm(&mut before, index, index as u64 + 1);
    }
    let actual = execute(&mut fixture, &[0x0f, 0x77], &before);
    let expected = after(&before, 2, true);
    assert_eq!(actual, expected);
}

#[test]
fn lane_families_keep_all_eight_bytes() {
    for (bytes, left, right, expected) in [
        (
            &[0x0f, 0xfc, 0xc1][..],
            0x0101_0101_0101_0101,
            0x0202_0202_0202_0202,
            0x0303_0303_0303_0303,
        ),
        (
            &[0x0f, 0xd5, 0xc1][..],
            0x000a_000a_000a_000a,
            0x000a_000a_000a_000a,
            0x0064_0064_0064_0064,
        ),
        (
            &[0x0f, 0x68, 0xc1][..],
            0x4433_2211_0000_0000,
            0x8877_6655_0000_0000,
            0x8844_7733_6622_5511,
        ),
        (
            &[0x0f, 0x62, 0xc1][..],
            0x0000_0000_aaaa_aaaa,
            0x0000_0000_bbbb_bbbb,
            0xbbbb_bbbb_aaaa_aaaa,
        ),
        (
            &[0x0f, 0x76, 0xc1][..],
            0x2222_2222_1111_1111,
            0x2222_2222_0000_0000,
            0xffff_ffff_0000_0000,
        ),
    ] {
        let mut fixture = Fixture::new(CAPACITY);
        let mut before = state(&fixture);
        set_mm(&mut before, 0, left);
        set_mm(&mut before, 1, right);
        let actual = execute(&mut fixture, bytes, &before);
        let mut expected_frame = after(&before, 3, false);
        set_mm(&mut expected_frame, 0, expected);
        assert_eq!(actual, expected_frame, "bytes={bytes:02x?}");
    }
}

#[test]
fn variable_shifts_use_the_full_64_bit_count() {
    for (bytes, source, expected) in [
        (
            &[0x0f, 0xf3, 0xc1][..],
            0x0000_0000_89ab_cdef,
            0x89ab_cdef_0000_0000,
        ),
        (
            &[0x0f, 0xd3, 0xc1][..],
            0x0004_0003_0002_0001,
            0x0000_0000_0004_0003,
        ),
    ] {
        let mut fixture = Fixture::new(CAPACITY);
        let mut before = state(&fixture);
        set_mm(&mut before, 0, source);
        set_mm(&mut before, 1, 32);
        let actual = execute(&mut fixture, bytes, &before);
        let mut expected_frame = after(&before, 3, false);
        set_mm(&mut expected_frame, 0, expected);
        assert_eq!(actual, expected_frame, "bytes={bytes:02x?}");
    }
}

#[test]
fn movq_memory_load_and_store_keep_exact_eight_byte_contract() {
    let mut fixture = Fixture::new(CAPACITY);
    let value: u64 = 0x0123_4567_89ab_cdef;
    fixture.write_bytes((SLOT + 1) as usize, &value.to_le_bytes());
    let mut before = state(&fixture);
    before.gpr[3] = SLOT + 1;
    let actual = execute(&mut fixture, &[0x0f, 0x6f, 0x03], &before);
    let mut expected = after(&before, 3, false);
    set_mm(&mut expected, 0, value);
    assert_eq!(actual, expected);

    let replacement: u64 = 0xfedc_ba98_7654_3210;
    set_mm(&mut before, 1, replacement);
    let actual = execute(&mut fixture, &[0x0f, 0x7f, 0x0b], &before);
    let expected = after(&before, 3, false);
    assert_eq!(actual, expected);
    assert_eq!(fixture.read(SLOT + 1), replacement);
}

#[test]
fn mmx_writes_set_architectural_ffff_upper_bytes_on_destination_slot() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = state(&fixture);
    before.x87[0] = [0x11; 16];
    before.x87[2] = [0x22; 16];
    before.gpr[0] = 0x0123_4567_89ab_cdef;
    let actual = execute(&mut fixture, &[0x48, 0x0f, 0x6e, 0xc0], &before);
    assert_eq!(&actual.x87[0][..8], &before.gpr[0].to_le_bytes());
    assert_eq!(&actual.x87[0][8..10], &0xffff_u16.to_le_bytes());
    assert_eq!(&actual.x87[0][10..], &[0; 6]);
    assert_eq!(actual.x87[2], [0x22; 16]);
}

#[test]
fn movntq_and_maskmovq_respect_bit7_fault_suppression_and_mmx_transition() {
    let mut fixture = Fixture::new(CAPACITY);

    // 1. MOVNTQ [rbx+1], mm1（0F E7 4B 01）：非对齐 8 字节写入并置 FTW=0、TOP=0。
    let value: u64 = 0x1122_3344_5566_7788;
    let mut before = state(&fixture);
    before.gpr[3] = SLOT;
    set_mm(&mut before, 1, value);
    let actual = execute(&mut fixture, &[0x0f, 0xe7, 0x4b, 0x01], &before);
    assert_eq!(actual, after(&before, 4, false));
    assert_eq!(fixture.read(SLOT + 1), value);

    // 2. MASKMOVQ mm0, mm1（0F F7 C1）：仅写 bit 7 == 1 的字节，保持其余字节不变并置 FTW=0、TOP=0。
    fixture.write_bytes(SLOT as usize, &[0xaa; 8]);
    let mut before = state(&fixture);
    before.gpr[7] = SLOT; // rdi
    set_mm(&mut before, 0, u64::from_le_bytes([1, 2, 3, 4, 5, 6, 7, 8]));
    set_mm(
        &mut before,
        1,
        u64::from_le_bytes([0x80, 0x7f, 0xff, 0x00, 0x81, 0x01, 0xfe, 0x40]),
    );
    let actual = execute(&mut fixture, &[0x0f, 0xf7, 0xc1], &before);
    assert_eq!(actual, after(&before, 3, false));
    assert_eq!(
        fixture.read(SLOT).to_le_bytes(),
        [1, 0xaa, 3, 0xaa, 5, 0xaa, 7, 0xaa]
    );

    // 3. MASKMOVQ 全零 bit 7 掩码指向未映射保护页（CAPACITY）：零缺页、零 SIGSEGV，且完成 MMX 状态转换！
    let mut before = state(&fixture);
    before.gpr[7] = CAPACITY as u64; // 窗口上端 PROT_NONE 保护页
    set_mm(&mut before, 0, 0xdead_beef_cafe_babe);
    set_mm(&mut before, 1, 0x7f7f_7f7f_7f7f_7f7f); // 所有字节 bit 7 == 0
    let actual = execute(&mut fixture, &[0x0f, 0xf7, 0xc1], &before);
    assert_eq!(actual, after(&before, 3, false));

    // 4. MASKMOVQ 跨保护页边界：前 4 字节在可写页（bit 7 == 1）、后 4 字节在 PROT_NONE（bit 7 == 0）无故障。
    let boundary = CAPACITY as u64 - 4;
    fixture.write_bytes(boundary as usize, &[0x55; 4]);
    let mut before = state(&fixture);
    before.gpr[7] = boundary;
    set_mm(
        &mut before,
        0,
        u64::from_le_bytes([0x10, 0x20, 0x30, 0x40, 0x99, 0x99, 0x99, 0x99]),
    );
    set_mm(
        &mut before,
        1,
        u64::from_le_bytes([0x80, 0x00, 0xff, 0x80, 0x7f, 0x00, 0x00, 0x00]),
    );
    let actual = execute(&mut fixture, &[0x0f, 0xf7, 0xc1], &before);
    assert_eq!(actual, after(&before, 3, false));
    assert_eq!(
        &fixture.bytes()[boundary as usize..CAPACITY],
        &[0x10, 0x55, 0x30, 0x40]
    );

    // 5. 32 位 Isa::X86 MASKMOVQ 全零 bit 7 掩码指向未映射 [EDI] 同样零故障并完成 MMX 状态转换。
    let x86_code = fixture.publish(
        Compiler::compile(
            Source::new(Isa::X86, PC, &[0x0f, 0xf7, 0xc1][..]).unwrap(),
            target(),
        )
        .unwrap(),
    );
    let mut x86_state = Frame::new(Isa::X86);
    x86_state.pc = PC;
    x86_state.gpr[4] = 0x8000;
    x86_state.gpr[7] = CAPACITY as u64;
    x86_state.window_base = fixture.memory.base();
    x86_state.x87_status = 0x037f | (5u64 << 27) | (0xffff_u64 << 32);
    set_mm(&mut x86_state, 0, 0x1234_5678_9abc_def0);
    set_mm(&mut x86_state, 1, 0x7f00_7f00_7f00_7f00);
    assert_eq!(
        fixture.execute(&x86_code, &mut x86_state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!((x86_state.x87_status >> 27) & 7, 0);
    assert_eq!((x86_state.x87_status >> 32) & 0xffff, 0);

    // 6. 非法操作数形态（MOVNTQ 寄存器目的 / MASKMOVQ 内存操作数）报 DecodeError::Invalid（#UD）。
    for bad in [&[0x0f, 0xe7, 0xc1][..], &[0x0f, 0xf7, 0x00][..]] {
        assert!(matches!(
            Compiler::compile(Source::new(Isa::X64, PC, bad).unwrap(), target()),
            Err(crate::backend::CompileError::Decode(
                crate::frontend::DecodeError::Invalid { .. }
            ))
        ));
    }
}
