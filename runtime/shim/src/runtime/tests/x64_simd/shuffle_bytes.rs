//! PSHUFB 的全部 8 位控制索引与 TBL 对应关系。
use super::*;

#[test]
fn every_byte_control_selects_only_the_low_four_bits_or_zeroes() {
    let mut fixture = Fixture::new(CAPACITY);
    let bytes = encoding(Some(0x66), 0x3800, 3, 7, false, false);
    let code = fixture.code(PC, &bytes);
    let left = core::array::from_fn(|index| index as u8);
    for control in 0..=u8::MAX {
        let right = [control; 16];
        let mut before = state(&fixture);
        before.q[3] = left;
        before.q[7] = right;
        let mut expected = finish(&before, bytes.len());
        expected.q[3] = core::array::from_fn(|_| {
            if control & 0x80 == 0 {
                left[usize::from(control & 0x0f)]
            } else {
                0
            }
        });
        let mut actual = before;
        assert_eq!(
            fixture.execute(&code, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough),
            "control={control:#04x}"
        );
        assert_eq!(actual, expected, "control={control:#04x}");
    }
}
