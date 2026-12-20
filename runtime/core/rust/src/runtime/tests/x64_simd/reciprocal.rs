//! RCPPS 的近似边界、特殊值和不产生 x86 浮点异常的契约。
use super::*;

pub(super) fn evaluate(input: [u8; 16]) -> [u8; 16] {
    core::array::from_fn(|index| {
        let lane = index / 4;
        let bits = u32::from_le_bytes(input[lane * 4..lane * 4 + 4].try_into().unwrap());
        reciprocal(bits).to_le_bytes()[index % 4]
    })
}

fn reciprocal(bits: u32) -> u32 {
    let sign = bits & 0x8000_0000;
    let absolute = bits & 0x7fff_ffff;
    if absolute < 0x0080_0000 {
        sign | 0x7f80_0000
    } else if absolute > 0x7f80_0000 {
        bits | 0x0040_0000
    } else if absolute > 0x7e80_0000 {
        sign
    } else {
        (1.0_f32 / f32::from_bits(bits)).to_bits()
    }
}

#[test]
fn reciprocal_covers_special_values_rounding_and_the_complete_frame() {
    let lanes: [u32; 16] = [
        0x0000_0000,
        0x8000_0000,
        0x0000_0001,
        0x807f_ffff,
        0x7f80_0000,
        0xff80_0000,
        0x7fc1_2345,
        0xff81_2345,
        0x3f80_0000,
        0x4000_0000,
        0xc080_0000,
        0x0080_0000,
        0x7e80_0000,
        0x7e80_0001,
        0x7f7f_ffff,
        0xfe80_0001,
    ];
    let input = core::array::from_fn(|index| lanes[index / 4].to_le_bytes()[index % 4]);
    let output = evaluate(input);
    let mut fixture = Fixture::new(CAPACITY);
    for mxcsr in [0, 0x1f80, 0x2000, 0x6000, 0xffff] {
        for destination in 0..16 {
            for source in [destination, (destination + 5) % 16] {
                let instruction = encoding(None, 0x53, destination, source, false, false);
                let code = fixture.code(PC, &instruction);
                let mut before = state(&fixture);
                before.q[source as usize] = input;
                before.fpcr = 0x03c0_0000;
                before.fpsr = 0x0800_009f;
                before.mxcsr = mxcsr;
                let mut expected = finish(&before, instruction.len());
                expected.q[destination as usize] = output;
                let mut actual = before;
                assert_eq!(
                    fixture.execute(&code, &mut actual),
                    Stop::Boundary(ExitKind::Fallthrough)
                );
                assert_eq!(
                    actual, expected,
                    "mxcsr={mxcsr:#x} dst={destination} src={source}"
                );
            }

            let instruction = encoding(None, 0x53, destination, 3, true, false);
            let code = fixture.code(PC, &instruction);
            fixture.write_bytes(SLOT as usize, &input);
            let mut before = state(&fixture);
            before.fpcr = 0x03c0_0000;
            before.fpsr = 0x0800_009f;
            before.mxcsr = mxcsr;
            let mut expected = finish(&before, instruction.len());
            expected.q[destination as usize] = output;
            let mut actual = before;
            assert_eq!(
                fixture.execute(&code, &mut actual),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_eq!(
                actual, expected,
                "memory mxcsr={mxcsr:#x} dst={destination}"
            );
        }
    }
}
