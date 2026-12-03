use super::*;
use crate::runtime::tests::{x64_flags::cases::CONDITIONS, x64_integer::Alu};

#[test]
fn product_preserves_every_fast_condition_from_preceding_integer_arithmetic() {
    let mut fixture = Fixture::new(CAPACITY);
    for operation in OperationCase::products() {
        for memory in [false, true] {
            for condition in CONDITIONS {
                let mut bytes = vec![0x48, 0x01, 0xd0];
                bytes.extend(encoding(
                    operation.prefix,
                    operation.opcode,
                    2,
                    3,
                    memory,
                    false,
                ));
                bytes.extend([condition.opcode, 0x10]);
                let code = fixture.code(PC, &bytes);
                for (left, right) in [(0, 0), (u64::MAX, 1), (0x7fff_ffff_ffff_ffff, 1), (3, 1)] {
                    let mut before = state(&fixture);
                    before.gpr[0] = left;
                    before.gpr[2] = right;
                    before.fpsr = 0x81;
                    let vector_right = before.q[3];
                    fixture.write_bytes(SLOT as usize, &vector_right);
                    let (value, flags) = Alu::Add.outcome(64, left, right, before.flags);
                    let mut expected = finish(&before, bytes.len());
                    expected.gpr[0] = value;
                    expected.flags = flags;
                    expected.q[2] = operation.kind.apply(before.q[2], vector_right);
                    let taken = (condition.predicate)(flags);
                    let kind = if taken {
                        ExitKind::Jump
                    } else {
                        ExitKind::Fallthrough
                    };
                    expected.pc += if taken { 16 } else { 0 };
                    expected.exit = kind.encode(if taken { 2 } else { 0 });
                    let mut actual = before;
                    assert_eq!(fixture.execute(&code, &mut actual), Stop::Boundary(kind));
                    assert_eq!(
                        actual, expected,
                        "{operation:?} memory={memory} {}",
                        condition.name
                    );
                }
            }
        }
    }
}
