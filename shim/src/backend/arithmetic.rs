//! 共享整数运算与延迟标志位发射。

use super::{CompileError, Compiler};
use crate::ir::{Binary, Flags, Register, Value, Width};
use dynasm::dynasm;
use dynasmrt::DynasmApi;

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
impl Compiler {
    pub(super) fn binary(
        &mut self,
        kind: Binary,
        destination: Option<Register>,
        left: Value,
        right: Value,
        width: Width,
        flags: Flags,
    ) -> Result<(), CompileError> {
        if !matches!(width, Width::Word | Width::Double) {
            return Err(CompileError::Unsupported("narrow ALU"));
        }
        if flags != Flags::X64
            && matches!(kind, Binary::Add | Binary::Sub)
            && let Value::Immediate(immediate) = right
            && immediate < 4096
            && let Some(Register::Gpr(destination)) = destination
            && !Self::reserved(destination)
            && destination < 31
        {
            let mut source = self.read(left, 16)?;
            if source == 31 {
                self.constant(16, 0);
                source = 16;
            }
            let immediate = immediate as u32;
            match (kind, width, flags) {
                (Binary::Add, Width::Double, Flags::A64) => {
                    dynasm!(self.code; .arch aarch64; adds X(destination), XSP(source), immediate)
                }
                (Binary::Add, Width::Word, Flags::A64) => {
                    dynasm!(self.code; .arch aarch64; adds W(destination), WSP(source), immediate)
                }
                (Binary::Add, Width::Double, _) => {
                    dynasm!(self.code; .arch aarch64; add XSP(destination), XSP(source), immediate)
                }
                (Binary::Add, Width::Word, _) => {
                    dynasm!(self.code; .arch aarch64; add WSP(destination), WSP(source), immediate)
                }
                (Binary::Sub, Width::Double, Flags::A64) => {
                    dynasm!(self.code; .arch aarch64; subs X(destination), XSP(source), immediate)
                }
                (Binary::Sub, Width::Word, Flags::A64) => {
                    dynasm!(self.code; .arch aarch64; subs W(destination), WSP(source), immediate)
                }
                (Binary::Sub, Width::Double, _) => {
                    dynasm!(self.code; .arch aarch64; sub XSP(destination), XSP(source), immediate)
                }
                (Binary::Sub, Width::Word, _) => {
                    dynasm!(self.code; .arch aarch64; sub WSP(destination), WSP(source), immediate)
                }
                _ => unreachable!("matched add/sub width"),
            }
            return Ok(());
        }
        let left = self.read(left, 16)?;
        let right = self.read(right, 17)?;
        let wide = width == Width::Double;
        let result = if flags == Flags::X64 {
            dynasm!(self.code; .arch aarch64; mov x19, X(left); mov x20, X(right));
            21
        } else {
            16
        };
        let (a, b) = if flags == Flags::X64 {
            (19, 20)
        } else {
            (left, right)
        };
        let set = flags != Flags::Preserve;
        match (kind, wide, set) {
            (Binary::Add, true, true) => {
                dynasm!(self.code; .arch aarch64; adds X(result), X(a), X(b))
            }
            (Binary::Add, false, true) => {
                dynasm!(self.code; .arch aarch64; adds W(result), W(a), W(b))
            }
            (Binary::Add, true, false) => {
                dynasm!(self.code; .arch aarch64; add X(result), X(a), X(b))
            }
            (Binary::Add, false, false) => {
                dynasm!(self.code; .arch aarch64; add W(result), W(a), W(b))
            }
            (Binary::Sub, true, true) => {
                dynasm!(self.code; .arch aarch64; subs X(result), X(a), X(b))
            }
            (Binary::Sub, false, true) => {
                dynasm!(self.code; .arch aarch64; subs W(result), W(a), W(b))
            }
            (Binary::Sub, true, false) => {
                dynasm!(self.code; .arch aarch64; sub X(result), X(a), X(b))
            }
            (Binary::Sub, false, false) => {
                dynasm!(self.code; .arch aarch64; sub W(result), W(a), W(b))
            }
            (Binary::And, true, _) => dynasm!(self.code; .arch aarch64; and X(result), X(a), X(b)),
            (Binary::And, false, _) => dynasm!(self.code; .arch aarch64; and W(result), W(a), W(b)),
            (Binary::Or, true, _) => dynasm!(self.code; .arch aarch64; orr X(result), X(a), X(b)),
            (Binary::Or, false, _) => dynasm!(self.code; .arch aarch64; orr W(result), W(a), W(b)),
            (Binary::Xor, true, _) => dynasm!(self.code; .arch aarch64; eor X(result), X(a), X(b)),
            (Binary::Xor, false, _) => dynasm!(self.code; .arch aarch64; eor W(result), W(a), W(b)),
        }
        if set && matches!(kind, Binary::And | Binary::Or | Binary::Xor) {
            if wide {
                dynasm!(self.code; .arch aarch64; tst X(result), X(result));
            } else {
                dynasm!(self.code; .arch aarch64; tst W(result), W(result));
            }
        }
        if flags == Flags::X64 {
            self.constant(22, (kind as u64 + 1) | if wide { 8 } else { 0 });
            self.known_flags = Some(kind);
        }
        if let Some(destination) = destination {
            self.write(destination, result, width)?;
        }
        Ok(())
    }
}
