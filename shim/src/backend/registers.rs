//! 寄存器驻留契约、帧装入/写回与常数物化。

use super::{CompileError, Compiler};
use crate::{
    ir::{Register, Value, Width},
    source::Isa,
    state::Frame,
};
use dynasm::dynasm;
use dynasmrt::DynasmApi;

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
impl Compiler {
    pub(super) fn reserved(index: u8) -> bool {
        matches!(index, 16 | 17 | 18 | 27 | 28)
    }

    /// guest GPR 此刻所在的硬件寄存器：普通 GPR 同号，驻留的保留寄存器为其载体。
    pub(super) fn hardware_register(&self, register: Register) -> Option<u8> {
        match (register, self.aliased(register)) {
            (_, Some(super::aliases::Place::Gpr(index))) => Some(index),
            (Register::Gpr(index), None) if index < 31 && !Self::reserved(index) => Some(index),
            _ => None,
        }
    }

    pub(super) fn load64(&mut self, destination: u8, offset: u32) {
        dynasm!(self.code; .arch aarch64; ldr X(destination), [x28, offset]);
    }

    pub(super) fn store64(&mut self, source: u8, offset: u32) {
        dynasm!(self.code; .arch aarch64; str X(source), [x28, offset]);
    }

    /// 最短的常数序列：位模式立即数一条 ORR；多数半字为全 1 时 MOVN 起头，
    /// 否则 MOVZ 起头，其余半字用 MOVK。
    pub(super) fn constant(&mut self, destination: u8, value: u64) {
        let chunks = [0, 16, 32, 48].map(|shift| ((value >> shift) & 0xffff) as u32);
        let zeros = chunks.iter().filter(|chunk| **chunk == 0).count();
        let ones = chunks.iter().filter(|chunk| **chunk == 0xffff).count();
        if zeros < 3
            && ones < 3
            && let Some(encoded) = dynasmrt::aarch64::encode_logical_immediate_64bit(value)
        {
            // ORR Xd, XZR, #imm：N:immr:imms 由 dynasmrt 编码。
            self.code
                .push_u32(0xb200_03e0 | (u32::from(encoded) << 10) | u32::from(destination));
            return;
        }
        if ones > zeros {
            let first = chunks
                .iter()
                .position(|chunk| *chunk != 0xffff)
                .unwrap_or(0);
            let inverse = !chunks[first] & 0xffff;
            let shift = first as u32 * 16;
            dynasm!(self.code; .arch aarch64; movn X(destination), inverse, LSL shift);
            for (index, chunk) in chunks.into_iter().enumerate() {
                if index != first && chunk != 0xffff {
                    let shift = index as u32 * 16;
                    dynasm!(self.code; .arch aarch64; movk X(destination), chunk, LSL shift);
                }
            }
        } else {
            self.movz_constant(destination, value);
        }
    }

    /// MOVZ 加非零半字的 MOVK。
    fn movz_constant(&mut self, destination: u8, value: u64) {
        dynasm!(self.code; .arch aarch64; movz X(destination), (value & 65535) as u32);
        for shift in [16, 32, 48] {
            let part = ((value >> shift) & 65535) as u32;
            if part != 0 {
                dynasm!(self.code; .arch aarch64; movk X(destination), part, LSL shift);
            }
        }
    }

    pub(super) fn guest_constant(&mut self, destination: u8, value: u64) {
        self.relocated_constant(destination, value, super::PcEncoding::Address);
    }

    /// pc 的派生常数，随产物重定位改写。调用方保证 encoding 对 pc 有定义。
    pub(super) fn relocated_constant(
        &mut self,
        destination: u8,
        pc: u64,
        encoding: super::PcEncoding,
    ) {
        let offset = self.code.offset().0 as u32;
        let value = encoding.encode(pc).expect("encodable guest PC");
        dynasm!(self.code; .arch aarch64; movz X(destination), (value & 65535) as u32);
        for shift in encoding.shifts(value) {
            let part = ((value >> shift) & 65535) as u32;
            dynasm!(self.code; .arch aarch64; movk X(destination), part, LSL shift);
        }
        self.guest_pc_relocations.push(super::GuestPcRelocation {
            offset,
            value: pc,
            encoding,
        });
    }

    pub(super) fn deferred_tag(&mut self, value: u64) {
        self.constant(22, value);
    }

    pub(super) fn read(&mut self, value: Value, scratch: u8) -> Result<u8, CompileError> {
        if let Value::Register(register) = value
            && let Some(place) = self.aliased(register)
        {
            return Ok(self.read_place(place, scratch));
        }
        Ok(match value {
            Value::Immediate(0) | Value::Register(Register::Zero) => 31,
            Value::Immediate(value) => {
                self.constant(scratch, value);
                scratch
            }
            Value::GuestPc(value) => {
                self.guest_constant(scratch, value);
                scratch
            }
            Value::Register(Register::Sp) if self.isa == Isa::A64 => {
                // 硬件 SP 承载 B + guest SP；逻辑值只在作为普通数值使用时换算。
                self.code.push_u32(0xcb3b_63e0 | u32::from(scratch)); // SUB Xs, SP, X27.
                scratch
            }
            Value::Register(Register::HighByte(index)) if self.isa == Isa::X64 && index < 4 => {
                dynasm!(self.code; .arch aarch64; ubfx X(scratch), X(index), 8, 8);
                scratch
            }
            Value::Register(Register::Gpr(index))
                if index < 31 && (self.isa != Isa::X64 || index < 16) =>
            {
                if Self::reserved(index) {
                    self.load64(scratch, Frame::register_offset(index));
                    scratch
                } else {
                    index
                }
            }
            _ => return Err(CompileError::Register),
        })
    }

    pub(super) fn write(
        &mut self,
        destination: Register,
        source: u8,
        width: Width,
    ) -> Result<(), CompileError> {
        if let Some(place) = self.aliased(destination) {
            self.write_place(place, source, width);
            return Ok(());
        }
        let offset = match destination {
            Register::Zero => return Ok(()),
            Register::HighByte(index)
                if self.isa == Isa::X64 && index < 4 && width == Width::Byte =>
            {
                dynasm!(self.code; .arch aarch64; bfi X(index), X(source), 8, 8);
                return Ok(());
            }
            Register::Sp if self.isa == Isa::A64 => {
                if width == Width::Word {
                    dynasm!(self.code; .arch aarch64; mov w17, W(source));
                    self.code.push_u32(0x8b3b_623f); // ADD SP, X17, X27.
                } else {
                    // ADD SP, Xs, X27（扩展寄存器形式可写 SP）。
                    self.code.push_u32(0x8b3b_601f | (u32::from(source) << 5));
                }
                return Ok(());
            }
            Register::Gpr(index) if index < 31 && (self.isa != Isa::X64 || index < 16) => {
                if Self::reserved(index) {
                    Some(Frame::register_offset(index))
                } else {
                    None
                }
            }
            _ => return Err(CompileError::Register),
        };
        if let Some(offset) = offset {
            if width == Width::Word {
                dynasm!(self.code; .arch aarch64; mov w17, W(source));
                self.store64(17, offset);
            } else {
                self.store64(source, offset);
            }
        } else if let Register::Gpr(index) = destination {
            match width {
                Width::Byte | Width::Half if self.isa == Isa::X64 => {
                    let bits = u32::from(width.bits());
                    dynasm!(self.code; .arch aarch64; bfi X(index), X(source), 0, bits);
                }
                Width::Byte | Width::Half | Width::Word => {
                    dynasm!(self.code; .arch aarch64; mov W(index), W(source))
                }
                Width::Double if index != source => {
                    dynasm!(self.code; .arch aarch64; mov X(index), X(source))
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub(super) fn home(register: Register) -> Result<u32, CompileError> {
        match register {
            Register::Gpr(index) if index < 31 => Ok(Frame::register_offset(index)),
            _ => Err(CompileError::Register),
        }
    }

    pub(super) fn extend_value(
        &mut self,
        destination: Register,
        source: Value,
        from: Width,
        to: Width,
        signed: bool,
    ) -> Result<(), CompileError> {
        if from.bits() >= to.bits() {
            return Err(CompileError::Unsupported("register extension width"));
        }
        let (source, shift) = match source {
            Value::Register(Register::HighByte(index))
                if self.isa == Isa::X64 && index < 4 && from == Width::Byte =>
            {
                (index, 8)
            }
            _ => (self.read(source, 16)?, 0),
        };
        let bits = u32::from(from.bits());
        let result = match destination {
            Register::Gpr(index)
                if index < if self.isa == Isa::X64 { 16 } else { 31 }
                    && !Self::reserved(index)
                    && self.aliased(destination).is_none()
                    && matches!(to, Width::Word | Width::Double) =>
            {
                index
            }
            _ => 16,
        };
        let opcode = match (signed, to == Width::Double) {
            (true, true) => 0x9340_0000,
            (true, false) => 0x1300_0000,
            (false, true) => 0xd340_0000,
            (false, false) => 0x5300_0000,
        };
        self.code.push_u32(
            opcode
                | (shift << 16)
                | ((shift + bits - 1) << 10)
                | (u32::from(source) << 5)
                | u32::from(result),
        );
        if result == 16 {
            self.write(destination, result, to)?;
        }
        Ok(())
    }
}
