//! x64 CPUID 的运行时叶分派与当前特性模型。
use super::*;

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
impl Compiler {
    pub(in crate::backend) fn x64_cpuid(
        &mut self,
        instruction: &Instruction,
    ) -> Result<(), CompileError> {
        const BASIC_ECX: u32 =
            (1 << 0) | (1 << 9) | (1 << 13) | (1 << 19) | (1 << 20) | (1 << 22) | (1 << 23);
        const BASIC_EDX: u32 = (1 << 0)
            | (1 << 1)
            | (1 << 2)
            | (1 << 3)
            | (1 << 4)
            | (1 << 5)
            | (1 << 6)
            | (1 << 7)
            | (1 << 8)
            | (1 << 11)
            | (1 << 12)
            | (1 << 13)
            | (1 << 14)
            | (1 << 15)
            | (1 << 16)
            | (1 << 17)
            | (1 << 19)
            | (1 << 21)
            | (1 << 23)
            | (1 << 24)
            | (1 << 25)
            | (1 << 26);
        const EXTENDED_ECX: u32 = (1 << 0) | (1 << 5) | (1 << 8);
        const EXTENDED_EDX: u32 = (1 << 0)
            | (1 << 8)
            | (1 << 11)
            | (1 << 15)
            | (1 << 20)
            | (1 << 23)
            | (1 << 24)
            | (1 << 29);
        let cases = [
            (0, [1, 0x756e_6547, 0x6c65_746e, 0x4965_6e69]),
            (1, [0x0004_0651, 8 << 8, BASIC_ECX, BASIC_EDX]),
            (0x8000_0000, [0x8000_0008, 0, 0, 0]),
            (0x8000_0001, [0, 0, EXTENDED_ECX, EXTENDED_EDX]),
            (0x8000_0007, [0, 0, 0, 1 << 8]),
            (0x8000_0008, [48 | (48 << 8), 0, 0, 0]),
        ];
        // CPUID不改变RFLAGS；比较叶号只使用临时寄存器，退出前恢复NZCV。
        self.code.push_u32(0xd53b_4200 | 17);
        let end = self.code.new_dynamic_label();
        let mut labels = Vec::with_capacity(cases.len());
        for (leaf, _) in &cases {
            self.constant(16, *leaf);
            let label = self.code.new_dynamic_label();
            dynasm!(self.code; .arch aarch64; cmp w0, w16; b.eq =>label);
            labels.push(label);
        }
        self.x64_cpuid_result([0; 4]);
        dynasm!(self.code; .arch aarch64; b =>end);
        for ((_, values), label) in cases.into_iter().zip(labels) {
            self.code.dynamic_label(label);
            self.x64_cpuid_result(values);
            dynasm!(self.code; .arch aarch64; b =>end);
        }
        self.code.dynamic_label(end);
        self.code.push_u32(0xd51b_4200 | 17);
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    fn x64_cpuid_result(&mut self, values: [u32; 4]) {
        for (register, value) in [0, 3, 1, 2].into_iter().zip(values) {
            if value == 0 {
                dynasm!(self.code; .arch aarch64; mov W(register), wzr);
            } else {
                self.constant(16, u64::from(value));
                dynasm!(self.code; .arch aarch64; mov W(register), w16);
            }
        }
    }
}
