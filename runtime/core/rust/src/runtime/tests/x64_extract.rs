//! PEXTR 的四种宽度、符号无关零扩展和精确内存写入。
use super::x64_fixture::Fixture;
use super::x64_simd::{CAPACITY, PC, SLOT, encoding, finish, state};
use super::*;
use crate::ir::Width;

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
fn extract_to_register_zero_extends_every_width() {
    let source = core::array::from_fn(|index| 0x80 + index as u8);
    for (opcode, width, lane, wide) in [
        (0x3a14, Width::Byte, 15, false),
        (0x3a15, Width::Half, 7, false),
        (0x3a16, Width::Word, 3, false),
        (0x3a16, Width::Double, 1, true),
    ] {
        let mut fixture = Fixture::new(CAPACITY);
        let mut before = state(&fixture);
        before.q[1] = source;
        before.gpr[0] = 0xdead_beef_dead_beef;
        let mut bytes = encoding(Some(0x66), opcode, 1, 0, false, wide);
        bytes.push(0xf0 | lane);
        let actual = execute(&mut fixture, &bytes, &before);
        let mut expected = finish(&before, bytes.len());
        let bytes_per_lane = usize::from(width.bits() / 8);
        let start = usize::from(lane) * bytes_per_lane;
        let mut selected = [0_u8; 8];
        selected[..bytes_per_lane].copy_from_slice(&source[start..start + bytes_per_lane]);
        expected.gpr[0] = u64::from_le_bytes(selected);
        assert_eq!(actual, expected, "width={width:?}");
    }
}

#[test]
fn extract_to_memory_writes_only_the_selected_width() {
    for (opcode, width, lane, wide) in [
        (0x3a14, Width::Byte, 15, false),
        (0x3a16, Width::Double, 1, true),
    ] {
        let mut fixture = Fixture::new(CAPACITY);
        fixture.write_bytes(SLOT as usize, &[0xcc; 32]);
        let source = core::array::from_fn(|index| 0x80 + index as u8);
        let mut before = state(&fixture);
        before.gpr[3] = SLOT + 1;
        before.q[1] = source;
        let mut bytes = encoding(Some(0x66), opcode, 1, 3, true, wide);
        bytes.push(lane);
        let actual = execute(&mut fixture, &bytes, &before);
        let expected = finish(&before, bytes.len());
        assert_eq!(actual, expected, "width={width:?}");
        let bytes_per_lane = usize::from(width.bits() / 8);
        let start = usize::from(lane) * bytes_per_lane;
        let memory = fixture.bytes();
        assert_eq!(
            &memory[(SLOT + 1) as usize..(SLOT + 1) as usize + bytes_per_lane],
            &source[start..start + bytes_per_lane]
        );
        assert_eq!(memory[SLOT as usize], 0xcc);
        assert_eq!(memory[(SLOT + 1 + bytes_per_lane as u64) as usize], 0xcc);
    }
}
