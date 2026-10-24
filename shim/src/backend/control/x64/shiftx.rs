//! BMI2 RORX/SHLX/SHRX/SARX：无标志移位与精确目的提交。
use super::*;

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
impl Compiler {
    pub(in crate::backend) fn x64_shiftx(
        &mut self,
        instruction: &Instruction,
        kind: ShiftXKind,
        destination: Register,
        source: Operand,
        count: Value,
        width: Width,
    ) -> Result<(), CompileError> {
        if !matches!(width, Width::Word | Width::Double) {
            return Err(CompileError::Unsupported("x64 BMI2 shift width"));
        }
        let preserve = self.layout(Layout {
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        if !self.x64_shiftx_source(instruction, source, width, preserve)? {
            return Ok(());
        }
        let count = self.read(count, 24)?;
        let mask = if width == Width::Double { 63 } else { 31 };
        dynasm!(self.code; .arch aarch64; and w24, W(count), mask);
        match (kind, width) {
            (ShiftXKind::Left, Width::Word) => {
                dynasm!(self.code; .arch aarch64; lslv w23, w23, w24)
            }
            (ShiftXKind::Right, Width::Word) => {
                dynasm!(self.code; .arch aarch64; lsrv w23, w23, w24)
            }
            (ShiftXKind::Arithmetic, Width::Word) => {
                dynasm!(self.code; .arch aarch64; asrv w23, w23, w24)
            }
            (ShiftXKind::RotateRight, Width::Word) => {
                dynasm!(self.code; .arch aarch64; rorv w23, w23, w24)
            }
            (ShiftXKind::Left, Width::Double) => {
                dynasm!(self.code; .arch aarch64; lslv x23, x23, x24)
            }
            (ShiftXKind::Right, Width::Double) => {
                dynasm!(self.code; .arch aarch64; lsrv x23, x23, x24)
            }
            (ShiftXKind::Arithmetic, Width::Double) => {
                dynasm!(self.code; .arch aarch64; asrv x23, x23, x24)
            }
            (ShiftXKind::RotateRight, Width::Double) => {
                dynasm!(self.code; .arch aarch64; rorv x23, x23, x24)
            }
            _ => unreachable!("validated BMI2 shift width"),
        }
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
        self.write(destination, 23, width)?;
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    fn x64_shiftx_source(
        &mut self,
        instruction: &Instruction,
        source: Operand,
        width: Width,
        preserve: u32,
    ) -> Result<bool, CompileError> {
        match source {
            Operand::Value(value) => {
                let source = self.read(value, 23)?;
                if source != 23 {
                    dynasm!(self.code; .arch aarch64; mov x23, X(source));
                }
            }
            Operand::Memory(address) => {
                if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
                    return Ok(false);
                }
                dynasm!(self.code; .arch aarch64; dmb ish);
                self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
                match width {
                    Width::Word => dynasm!(self.code; .arch aarch64; ldr w23, [x16]),
                    Width::Double => dynasm!(self.code; .arch aarch64; ldr x23, [x16]),
                    _ => unreachable!("validated BMI2 shift width"),
                }
                self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
                dynasm!(self.code; .arch aarch64; dmb ish);
            }
        }
        if width == Width::Word {
            dynasm!(self.code; .arch aarch64; mov w23, w23);
        }
        Ok(true)
    }
}
