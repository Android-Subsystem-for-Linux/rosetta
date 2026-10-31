//! 同输入的成对16位点积循环；有围栏的原生版本只作DMB成本对照模型。
mod cost;

use super::*;

core::arch::global_asm!(
    r#"
.text
.macro product_dot name, ordered
.p2align 4
.global \name
.hidden \name
.type \name,%function
\name:
    hint #38
    movi v1.4s,#0
1:
    .if \ordered
    dmb ish
    .endif
    ldr q0,[x0],#16
    .if \ordered
    dmb ish
    dmb ish
    .endif
    ldr q2,[x1],#16
    .if \ordered
    dmb ish
    .endif
    smull v16.4s,v0.4h,v2.4h
    smull2 v17.4s,v0.8h,v2.8h
    addp v0.4s,v16.4s,v17.4s
    add v1.4s,v1.4s,v0.4s
    subs x2,x2,#1
    b.ne 1b
    .if \ordered
    dmb ish
    .endif
    str q1,[x3]
    .if \ordered
    dmb ish
    .endif
    ret
.global \name\()_end
.hidden \name\()_end
\name\()_end:
.size \name,.-\name
.endm
product_dot shim_test_product_dot, 0
product_dot shim_test_product_dot_ordered, 1
"#
);

unsafe extern "C" {
    fn shim_test_product_dot(left: *const u8, right: *const u8, count: u64, output: *mut u8);
    fn shim_test_product_dot_ordered(
        left: *const u8,
        right: *const u8,
        count: u64,
        output: *mut u8,
    );
    fn shim_test_product_dot_end();
    fn shim_test_product_dot_ordered_end();
}

const LEFT: u64 = 0x5000;
const RIGHT: u64 = 0x18000;
const OUTPUT: u64 = 0x30000;
const MAX_COUNT: usize = 4096;
const BYTES: &[u8] = &[
    0x66, 0x0f, 0xef, 0xc9, 0xf3, 0x0f, 0x6f, 0x03, 0x66, 0x0f, 0xf5, 0x02, 0x66, 0x0f, 0xfe, 0xc8,
    0x48, 0x83, 0xc3, 0x10, 0x48, 0x83, 0xc2, 0x10, 0x48, 0x83, 0xe9, 0x01, 0x75, 0xe6, 0xf3, 0x0f,
    0x7f, 0x0e,
];

#[derive(Clone, Copy, Debug)]
enum Runner {
    Native,
    OrderedModel,
    Shim,
}

struct Dot {
    fixture: Fixture,
    code: Arc<Executable>,
    initial: Frame,
    state: Frame,
    left: Vec<i16>,
    right: Vec<i16>,
}

impl Dot {
    fn new() -> Self {
        let mut fixture = Fixture::new(256 * 1024);
        let left: Vec<_> = (0..MAX_COUNT * 8).map(|i| (i * 73 + 19) as i16).collect();
        let right: Vec<_> = (0..MAX_COUNT * 8)
            .map(|i| (i * 131 + 0x89ab) as i16)
            .collect();
        fixture.write_bytes(
            LEFT as usize,
            &left
                .iter()
                .flat_map(|x| x.to_le_bytes())
                .collect::<Vec<_>>(),
        );
        fixture.write_bytes(
            RIGHT as usize,
            &right
                .iter()
                .flat_map(|x| x.to_le_bytes())
                .collect::<Vec<_>>(),
        );
        let source = Source::new(Isa::X64, PC, BYTES).unwrap();
        let crate::frontend::Scan::Complete(block) =
            crate::frontend::Block::scan(PC, source, target().guest_a64()).unwrap()
        else {
            panic!("complete dot-product loop");
        };
        let artifact = Compiler::compile_block(block, target()).unwrap();
        capture(&artifact);
        let code = fixture.publish(artifact);
        let mut initial = state(&fixture);
        initial.fpsr = 0x81;
        initial.gpr[6] = OUTPUT;
        Self {
            fixture,
            code,
            state: initial.clone(),
            initial,
            left,
            right,
        }
    }

    fn expected(&self, count: usize) -> Frame {
        let mut sum = [0i128; 4];
        let mut last = [0i128; 4];
        for index in 0..count {
            for lane in 0..4 {
                let i = index * 8 + lane * 2;
                last[lane] = i128::from(self.left[i]) * i128::from(self.right[i])
                    + i128::from(self.left[i + 1]) * i128::from(self.right[i + 1]);
                sum[lane] += last[lane];
            }
        }
        let mut expected = finish(&self.initial, BYTES.len());
        expected.gpr[1] = 0;
        expected.gpr[2] = RIGHT + count as u64 * 16;
        expected.gpr[3] = LEFT + count as u64 * 16;
        expected.q[0] = core::array::from_fn(|i| (last[i / 4] as u32).to_le_bytes()[i % 4]);
        expected.q[1] = core::array::from_fn(|i| (sum[i / 4] as u32).to_le_bytes()[i % 4]);
        expected.flags = (expected.flags & !0x8d5) | 0x44;
        expected
    }

    fn call(&mut self, runner: Runner, count: u64) -> ([u8; 16], bool) {
        let base = self.fixture.memory.base();
        let output = (base + OUTPUT) as *mut u8;
        let complete = match runner {
            Runner::Native | Runner::OrderedModel => {
                let function = if matches!(runner, Runner::Native) {
                    shim_test_product_dot
                } else {
                    shim_test_product_dot_ordered
                };
                // SAFETY: 两段输入和输出互不重叠、足够大且存活；count为1..=MAX_COUNT，汇编只用caller-saved寄存器。
                unsafe {
                    function(
                        (base + LEFT) as *const u8,
                        (base + RIGHT) as *const u8,
                        count,
                        output,
                    );
                }
                true
            }
            Runner::Shim => {
                self.state.gpr[1] = count;
                self.state.gpr[2] = RIGHT;
                self.state.gpr[3] = LEFT;
                // SAFETY: 完整代码、窗口与Frame存活；有限循环仅访问夹具内两输入与输出，无并发映射改变。
                matches!(
                    unsafe { self.fixture.thread.run(&self.code, &mut self.state, base) },
                    Ok(Stop::Boundary(ExitKind::Fallthrough))
                )
            }
        };
        // SAFETY: 执行已返回，output指向夹具保留的可读16字节，数组按字节对齐，无并发访问。
        (unsafe { output.cast::<[u8; 16]>().read() }, complete)
    }

    fn capture_native(directory: &std::path::Path) {
        for (name, start, end, fences) in [
            (
                "dot-native",
                shim_test_product_dot as *const () as usize,
                shim_test_product_dot_end as *const () as usize,
                0,
            ),
            (
                "dot-dmb-model",
                shim_test_product_dot_ordered as *const () as usize,
                shim_test_product_dot_ordered_end as *const () as usize,
                6,
            ),
        ] {
            // SAFETY: 静态汇编标签包围完整函数，标签之间为常驻只读代码。
            let bytes = unsafe { std::slice::from_raw_parts(start as *const u8, end - start) };
            assert_eq!(
                bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .filter(|x| u32::from_le_bytes(**x) == 0xd503_3bbf)
                    .count(),
                fences
            );
            std::fs::write(directory.join(format!("{name}.native-code")), bytes).unwrap();
        }
    }
}

#[test]
fn packed_dot_loop_matches_independent_wide_sum_and_both_native_references() {
    let mut dot = Dot::new();
    for count in [1, 64, MAX_COUNT] {
        let expected = dot.expected(count);
        let original = dot.fixture.bytes();
        for runner in [Runner::Native, Runner::OrderedModel, Runner::Shim] {
            dot.fixture
                .write_bytes(OUTPUT as usize, &expected.q[1].map(|byte| !byte));
            assert_eq!(
                dot.call(runner, count as u64),
                (expected.q[1], true),
                "{runner:?} count={count}"
            );
            let mut memory = original.clone();
            memory[OUTPUT as usize..OUTPUT as usize + 16].copy_from_slice(&expected.q[1]);
            assert_eq!(dot.fixture.bytes(), memory);
            if matches!(runner, Runner::Shim) {
                assert_eq!(dot.state, expected);
            }
        }
    }
}
