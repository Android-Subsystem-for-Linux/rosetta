//! JRCXZ/JECXZ 的计数宽度、目标和不改 flags 的控制转移。
use super::*;

const CAPACITY: usize = 65536;

#[test]
fn counter_branches_use_the_address_size_width() {
    for (bytes, wide) in [(&[0xe3, 0x05][..], true), (&[0x67, 0xe3, 0x05][..], false)] {
        for count in [0, 1, 0x1_0000_0000, 0x1_0000_0001] {
            let mut fixture = Fixture::new(CAPACITY);
            let code = fixture.code(PC, bytes);
            let mut before = fixture.state(PC, STACK);
            before.gpr[1] = count;
            let mut expected = before.clone();
            let taken = if wide { count == 0 } else { count as u32 == 0 };
            expected.pc = if taken {
                PC + bytes.len() as u64 + 5
            } else {
                PC + bytes.len() as u64
            };
            expected.exit = if taken {
                ExitKind::Jump.encode(bytes.len() as u8)
            } else {
                ExitKind::Fallthrough.encode(0)
            };
            let mut actual = before;
            assert_eq!(
                fixture.execute(&code, &mut actual),
                Stop::Boundary(if taken {
                    ExitKind::Jump
                } else {
                    ExitKind::Fallthrough
                }),
                "wide={wide} count={count:#x}"
            );
            assert_eq!(actual, expected, "wide={wide} count={count:#x}");
        }
    }
}
