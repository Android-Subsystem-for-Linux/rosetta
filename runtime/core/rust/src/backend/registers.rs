//! 寄存器驻留契约、帧装入/写回与常数物化。

use super::{CompileError, Compiler};
use crate::{
    ir::{Instruction, Register, Value, Width},
    recovery::{Binding, Layout, Location, Pc},
    source::Isa,
    state::Frame,
};
use dynasm::dynasm;
use dynasmrt::{DynasmApi, DynasmLabelApi};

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

    pub(super) fn constant(&mut self, destination: u8, value: u64) {
        for word in Self::constant_words(destination, value)
            .into_iter()
            .flatten()
        {
            self.code.push_u32(word);
        }
    }

    /// 最短的常数序列：位模式立即数一条 ORR；多数半字为全 1 时 MOVN 起头，
    /// 否则 MOVZ 起头；起头指令装第一个非填充半字，其余非填充半字用 MOVK。
    fn constant_words(destination: u8, value: u64) -> [Option<u32>; 4] {
        let destination = u32::from(destination);
        let chunks = [0, 16, 32, 48].map(|shift| ((value >> shift) & 0xffff) as u32);
        let zeros = chunks.iter().filter(|chunk| **chunk == 0).count();
        let ones = chunks.iter().filter(|chunk| **chunk == 0xffff).count();
        let mut words = [None; 4];
        if zeros < 3
            && ones < 3
            && let Some(encoded) = dynasmrt::aarch64::encode_logical_immediate_64bit(value)
        {
            // ORR Xd, XZR, #imm：N:immr:imms 由 dynasmrt 编码。
            words[0] = Some(0xb200_03e0 | (u32::from(encoded) << 10) | destination);
            return words;
        }
        // MOVN 的立即数取反后装入，填充半字为全 1；MOVZ 的填充半字为 0。
        let (opcode, filler) = if ones > zeros {
            (0x9280_0000, 0xffff)
        } else {
            (0xd280_0000, 0)
        };
        let first = chunks
            .iter()
            .position(|chunk| *chunk != filler)
            .unwrap_or(0);
        let mut next = 0;
        for (index, chunk) in chunks.into_iter().enumerate() {
            if index == first || chunk != filler {
                let (opcode, chunk) = if index == first {
                    (opcode, chunk ^ filler)
                } else {
                    (0xf280_0000, chunk)
                };
                words[next] = Some(opcode | ((index as u32) << 21) | (chunk << 5) | destination);
                next += 1;
            }
        }
        words
    }

    /// 一条 LDR（literal）读取的 64 位常数；值放在产物末尾，不随产物重定位。
    pub(super) fn literal(&mut self, destination: u8, value: u64) {
        let label = self.code.new_dynamic_label();
        self.literals.push((label, value));
        dynasm!(self.code; .arch aarch64; ldr X(destination), =>label);
    }

    /// 常数在全部代码与出口槽之后，按 8 字节对齐。
    pub(super) fn finish_literals(&mut self) {
        if self.literals.is_empty() {
            return;
        }
        if !self.offset().is_multiple_of(8) {
            dynasm!(self.code; .arch aarch64; .u32 0);
        }
        for (label, value) in std::mem::take(&mut self.literals) {
            dynasm!(self.code; .arch aarch64; =>label; .u64 value);
        }
    }

    /// guest PC 常数，随产物重定位改写。
    pub(super) fn guest_constant(&mut self, destination: u8, value: u64) {
        let offset = self.code.offset().0 as u32;
        dynasm!(self.code; .arch aarch64; movz X(destination), (value & 65535) as u32);
        for &shift in super::GuestPcRelocation::shifts(value) {
            let part = ((value >> shift) & 65535) as u32;
            dynasm!(self.code; .arch aarch64; movk X(destination), part, LSL shift);
        }
        self.guest_pc_relocations
            .push(super::GuestPcRelocation { offset, value });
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

    /// 常数与 guest PC 常数直接写进目的的硬件寄存器。一条指令装不下时，先登记一个
    /// “本条已完成、目的为该常数”的恢复点：序列中途被打断时目的只改了一半，恢复直接
    /// 采用常数值并前进到下一条（与区域内 BL 写 LR 的做法相同）。
    pub(super) fn move_value(
        &mut self,
        instruction: &Instruction,
        destination: Register,
        source: Value,
        width: Width,
    ) -> Result<(), CompileError> {
        if matches!(width, Width::Word | Width::Double)
            && let Some(index) = self.hardware_register(destination)
        {
            match source {
                Value::Immediate(value) => {
                    let value = value & width.mask();
                    if let [Some(word), None, ..] = Self::constant_words(index, value) {
                        self.code.push_u32(word);
                        self.preserve_a64_mapped_base(Some(index));
                        return Ok(());
                    }
                    self.commit_constant(instruction, destination, Location::Constant(value));
                    self.constant(index, value);
                    self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                    self.preserve_a64_mapped_base(Some(index));
                    return Ok(());
                }
                Value::GuestPc(value) if width == Width::Double => {
                    self.commit_constant(instruction, destination, Location::GuestPc(value));
                    self.guest_constant(index, value);
                    self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                    self.preserve_a64_mapped_base(Some(index));
                    return Ok(());
                }
                _ => {}
            }
        }
        let source = self.read(source, 16)?;
        self.write(destination, source, width)
    }

    fn commit_constant(
        &mut self,
        instruction: &Instruction,
        destination: Register,
        value: Location,
    ) {
        let layout = self.layout(Layout {
            bindings: [Binding {
                register: destination,
                location: value,
            }]
            .into(),
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.next_pc()), layout, false);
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
