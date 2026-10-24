//! BMI2 PDEP/PEXT：按 mask 顺序取放位，零/全一掩码走快路径。
use super::*;
use crate::backend::control::range::ConditionalBranch;

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
impl Compiler {
    pub(in crate::backend) fn x64_permute(
        &mut self,
        instruction: &Instruction,
        kind: BitPermuteKind,
        destination: Register,
        source: Register,
        mask: Operand,
        width: Width,
    ) -> Result<(), CompileError> {
        if !matches!(width, Width::Word | Width::Double) {
            return Err(CompileError::Unsupported("x64 bit permute width"));
        }
        let preserve = self.layout(Layout {
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        let source = self.read(Value::Register(source), 23)?;
        if source != 23 {
            dynasm!(self.code; .arch aarch64; mov x23, X(source));
        }
        if !self.x64_permute_mask(instruction, mask, width, preserve)? {
            return Ok(());
        }
        self.x64_permute_value(kind, width);
        self.known_flags = None;
        let layout = self.layout(Layout {
            bindings: vec![Binding {
                register: destination,
                location: Location::Frame(destination),
            }],
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), layout, false);
        self.write(destination, 25, width)?;
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    fn x64_permute_mask(
        &mut self,
        instruction: &Instruction,
        mask: Operand,
        width: Width,
        preserve: u32,
    ) -> Result<bool, CompileError> {
        match mask {
            Operand::Value(value) => {
                let mask = self.read(value, 24)?;
                if mask != 24 {
                    dynasm!(self.code; .arch aarch64; mov x24, X(mask));
                }
            }
            Operand::Memory(address) => {
                if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
                    return Ok(false);
                }
                dynasm!(self.code; .arch aarch64; dmb ish);
                self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
                match width {
                    Width::Word => dynasm!(self.code; .arch aarch64; ldr w24, [x16]),
                    Width::Double => dynasm!(self.code; .arch aarch64; ldr x24, [x16]),
                    _ => unreachable!("validated bit permute width"),
                }
                self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
                dynasm!(self.code; .arch aarch64; dmb ish);
            }
        }
        if width == Width::Word {
            dynasm!(self.code; .arch aarch64; mov w24, w24; mov w23, w23);
        }
        Ok(true)
    }

    fn x64_permute_value(&mut self, kind: BitPermuteKind, width: Width) {
        let done = self.code.new_dynamic_label();
        let identity = self.code.new_dynamic_label();
        let loop_head = self.code.new_dynamic_label();
        let skip = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; mov x25, xzr);
        self.zero_condition(24, true, false, done);
        let mask = width.mask();
        self.constant(16, mask);
        dynasm!(self.code; .arch aarch64; cmp x24, x16; b.eq =>identity);
        dynasm!(self.code; .arch aarch64; mov x26, xzr; mov x17, xzr);
        self.code.dynamic_label(loop_head);
        dynasm!(self.code; .arch aarch64; lsr x16, x24, x26);
        self.zero_condition(16, true, false, done);
        dynasm!(self.code; .arch aarch64; cmp x17, u32::from(width.bits()));
        self.conditional_branch(ConditionalBranch::Flags(2), done);
        dynasm!(self.code; .arch aarch64; lsr x16, x24, x26; and x16, x16, 1);
        self.zero_condition(16, true, false, skip);
        match kind {
            BitPermuteKind::Deposit => {
                dynasm!(self.code; .arch aarch64;
                    lsr x16, x23, x17;
                    and x16, x16, 1;
                    lslv x16, x16, x26;
                    orr x25, x25, x16
                );
            }
            BitPermuteKind::Extract => {
                dynasm!(self.code; .arch aarch64;
                    lsr x16, x23, x26;
                    and x16, x16, 1;
                    lslv x16, x16, x17;
                    orr x25, x25, x16
                );
            }
        }
        dynasm!(self.code; .arch aarch64; add x17, x17, 1);
        self.code.dynamic_label(skip);
        dynasm!(self.code; .arch aarch64; add x26, x26, 1; cmp x26, u32::from(width.bits()));
        self.conditional_branch(ConditionalBranch::Flags(1), loop_head);
        dynasm!(self.code; .arch aarch64; b =>done; =>identity; mov x25, x23);
        self.code.dynamic_label(done);
    }
}
