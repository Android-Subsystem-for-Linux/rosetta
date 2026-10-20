//! 共享 A64 发射器，产生与进程地址无关的代码和精确 guest PC 区间。
#![forbid(unsafe_code)]

use crate::{
    frontend::{self, DecodeError},
    ir::*,
    source::{Isa, Source},
    state::Frame,
};
use dynasm::dynasm;
use dynasmrt::{DynamicLabel, DynasmApi, DynasmLabelApi, VecAssembler, aarch64::Aarch64Relocation};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatePoint {
    pub start: u32,
    pub end: u32,
    pub guest_pc: u64,
    /// 这些区间内保留原来架构值的硬件位置；不是完整故障恢复表。
    pub memory: bool,
}

pub struct Artifact {
    source: Source,
    code: Vec<u8>,
    points: Vec<StatePoint>,
    instruction_count: usize,
}

impl Artifact {
    pub fn source(&self) -> &Source {
        &self.source
    }
    pub fn code(&self) -> &[u8] {
        &self.code
    }
    pub fn state_points(&self) -> &[StatePoint] {
        &self.points
    }
    pub fn instruction_count(&self) -> usize {
        self.instruction_count
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CompileError {
    #[error(transparent)]
    Decode(#[from] DecodeError),
    #[error("{pc:#x}: 当前寄存器契约不能直接发射 {word:08x}")]
    RegisterContract { pc: u64, word: u32 },
    #[error("不合法的共享操作寄存器")]
    Register,
    #[error("当前后端尚未实现此操作: {0}")]
    Unsupported(&'static str),
    #[error("发射重定位失败: {0}")]
    Relocation(String),
}

pub struct Compiler {
    code: VecAssembler<Aarch64Relocation>,
    labels: BTreeMap<u64, DynamicLabel>,
    points: Vec<StatePoint>,
    isa: Isa,
    stop: DynamicLabel,
    known_flags: Option<Binary>,
}

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
impl Compiler {
    pub fn compile(source: Source) -> Result<Artifact, CompileError> {
        let mut instructions = Vec::new();
        let mut offset = 0usize;
        while offset < source.bytes().len() {
            let instruction = frontend::decode(
                source.isa(),
                &source.bytes()[offset..],
                source.start() + offset as u64,
            )?;
            offset += usize::from(instruction.length);
            instructions.push(instruction);
        }
        let mut code = VecAssembler::new(0);
        let stop = code.new_dynamic_label();
        let labels = instructions
            .iter()
            .map(|i| (i.pc, code.new_dynamic_label()))
            .collect();
        let mut compiler = Self {
            code,
            labels,
            points: Vec::new(),
            isa: source.isa(),
            stop,
            known_flags: None,
        };
        // 从多条边进入的地方不能假定标志位由某个静态前驱产生。
        let mut incoming = BTreeMap::<u64, usize>::new();
        for instruction in &instructions {
            if let Operation::Exit {
                target: Value::Immediate(target),
                ..
            } = instruction.operation
            {
                *incoming.entry(target).or_default() += 1;
            }
        }
        for instruction in &instructions {
            let label = compiler.labels[&instruction.pc];
            compiler.code.dynamic_label(label);
            if incoming.contains_key(&instruction.pc) {
                compiler.known_flags = None;
            }
            let start = compiler.offset();
            compiler.emit(instruction)?;
            compiler.points.push(StatePoint {
                start,
                end: compiler.offset(),
                guest_pc: instruction.pc,
                memory: matches!(
                    instruction.operation,
                    Operation::Load { .. } | Operation::Store { .. }
                ),
            });
        }
        compiler.exit(ExitKind::Fallthrough, Value::Immediate(source.end()))?;
        compiler.code.dynamic_label(stop);
        let entry = Frame::ENTRY;
        // 原生返回地址在 Frame，不从 guest LR 或地址高位猜测。
        dynasm!(compiler.code; .arch aarch64; ldr x17, [x28, entry]; br x17);
        let code = compiler
            .code
            .finalize()
            .map_err(|e| CompileError::Relocation(e.to_string()))?;
        Ok(Artifact {
            source,
            code,
            points: compiler.points,
            instruction_count: instructions.len(),
        })
    }

    fn offset(&self) -> u32 {
        self.code.offset().0 as u32
    }

    fn reserved(index: u8) -> bool {
        matches!(index, 16 | 17 | 18 | 27 | 28)
    }

    fn load64(&mut self, destination: u8, offset: u32) {
        dynasm!(self.code; .arch aarch64; ldr X(destination), [x28, offset]);
    }
    fn store64(&mut self, source: u8, offset: u32) {
        dynasm!(self.code; .arch aarch64; str X(source), [x28, offset]);
    }
    fn constant(&mut self, destination: u8, value: u64) {
        dynasm!(self.code; .arch aarch64; movz X(destination), (value & 65535) as u32);
        for shift in [16, 32, 48] {
            let part = ((value >> shift) & 65535) as u32;
            if part != 0 {
                dynasm!(self.code; .arch aarch64; movk X(destination), part, LSL shift);
            }
        }
    }

    fn read(&mut self, value: Value, scratch: u8) -> Result<u8, CompileError> {
        Ok(match value {
            Value::Immediate(0) | Value::Register(Register::Zero) => 31,
            Value::Immediate(value) => {
                self.constant(scratch, value);
                scratch
            }
            Value::Register(Register::Sp) => {
                self.load64(scratch, Frame::SP);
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

    fn write(
        &mut self,
        destination: Register,
        source: u8,
        width: Width,
    ) -> Result<(), CompileError> {
        let offset = match destination {
            Register::Zero => return Ok(()),
            Register::Sp => Some(Frame::SP),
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

    fn address(&mut self, address: Address) -> Result<(), CompileError> {
        let base = self.read(address.base, 16)?;
        if base != 16 {
            dynasm!(self.code; .arch aarch64; mov x16, X(base));
        }
        if let Some((index, shift)) = address.index {
            let index = self.read(Value::Register(index), 17)?;
            dynasm!(self.code; .arch aarch64; add x16, x16, X(index), LSL u32::from(shift));
        }
        if address.displacement != 0 {
            self.constant(17, address.displacement as u64);
            dynasm!(self.code; .arch aarch64; add x16, x16, x17);
        }
        if address.address32 {
            dynasm!(self.code; .arch aarch64; mov w16, w16);
        }
        if let Some(slot) = address.segment {
            self.load64(17, Frame::TLS + slot as u32 * 8);
            dynasm!(self.code; .arch aarch64; add x16, x16, x17);
        }
        Ok(())
    }

    /// 普通 B+G 访存把可编码偏移留在 LDR/STR 中，避免先复制 base 再加常数。
    fn mapped_address(&mut self, address: Address, width: Width) -> Result<u32, CompileError> {
        let scale = u32::from(width.bits() / 8);
        if address.index.is_none()
            && !address.address32
            && address.segment.is_none()
            && let Ok(offset) = u32::try_from(address.displacement)
            && offset.is_multiple_of(scale)
            && offset / scale < 4096
        {
            let base = self.read(address.base, 16)?;
            dynasm!(self.code; .arch aarch64; add x16, x27, X(base));
            return Ok(offset);
        }
        self.address(address)?;
        dynasm!(self.code; .arch aarch64; add x16, x27, x16);
        Ok(0)
    }

    fn emit(&mut self, instruction: &Instruction) -> Result<(), CompileError> {
        match instruction.operation {
            Operation::Nop => {}
            Operation::A64 { word, touches, sp } => {
                let reserved = [16, 17, 18, 27, 28]
                    .iter()
                    .fold(0, |mask, index| mask | (1 << index));
                if touches & reserved != 0 || sp {
                    return Err(CompileError::RegisterContract {
                        pc: instruction.pc,
                        word,
                    });
                }
                self.code.push_u32(word);
            }
            Operation::Move {
                destination,
                source,
                width,
            } => {
                let source = self.read(source, 16)?;
                self.write(destination, source, width)?;
            }
            Operation::Address {
                destination,
                address,
                width,
            } => {
                self.address(address)?;
                self.write(destination, 16, width)?;
            }
            Operation::TlsRead { destination, slot } => {
                self.load64(16, Frame::TLS + slot as u32 * 8);
                self.write(destination, 16, Width::Double)?;
            }
            Operation::TlsWrite { source, slot } => {
                let source = self.read(Value::Register(source), 16)?;
                self.store64(source, Frame::TLS + slot as u32 * 8);
            }
            Operation::Load {
                destination,
                address,
                width,
                ordering,
            } => {
                let offset = self.mapped_address(address, width)?;
                let target = match destination {
                    Register::Gpr(index)
                        if index < 31
                            && !Self::reserved(index)
                            && !(self.isa == Isa::X64
                                && matches!(width, Width::Byte | Width::Half)) =>
                    {
                        index
                    }
                    Register::Zero => 31,
                    _ => 17,
                };
                if ordering == Ordering::X64Tso {
                    dynasm!(self.code; .arch aarch64; dmb ish);
                }
                match width {
                    Width::Byte => dynasm!(self.code; .arch aarch64; ldrb W(target), [x16, offset]),
                    Width::Half => dynasm!(self.code; .arch aarch64; ldrh W(target), [x16, offset]),
                    Width::Word => dynasm!(self.code; .arch aarch64; ldr W(target), [x16, offset]),
                    Width::Double => {
                        dynasm!(self.code; .arch aarch64; ldr X(target), [x16, offset])
                    }
                }
                if ordering == Ordering::X64Tso {
                    dynasm!(self.code; .arch aarch64; dmb ish);
                }
                if target == 17 {
                    self.write(destination, target, width)?;
                }
            }
            Operation::Store {
                source,
                address,
                width,
                ordering,
            } => {
                let offset = self.mapped_address(address, width)?;
                let source = self.read(source, 17)?;
                if ordering == Ordering::X64Tso {
                    dynasm!(self.code; .arch aarch64; dmb ish);
                }
                match width {
                    Width::Byte => dynasm!(self.code; .arch aarch64; strb W(source), [x16, offset]),
                    Width::Half => dynasm!(self.code; .arch aarch64; strh W(source), [x16, offset]),
                    Width::Word => dynasm!(self.code; .arch aarch64; str W(source), [x16, offset]),
                    Width::Double => {
                        dynasm!(self.code; .arch aarch64; str X(source), [x16, offset])
                    }
                }
                if ordering == Ordering::X64Tso {
                    dynasm!(self.code; .arch aarch64; dmb ish);
                }
            }
            Operation::Binary {
                kind,
                destination,
                left,
                right,
                width,
                flags,
            } => self.binary(kind, destination, left, right, width, flags)?,
            Operation::Exit {
                kind,
                target,
                condition,
            } => {
                if self.isa == Isa::X64 && matches!(kind, ExitKind::Call | ExitKind::Return) {
                    return Err(CompileError::Unsupported("x64 call/ret"));
                }
                if kind == ExitKind::Jump
                    && let Value::Immediate(target_pc) = target
                    && let Some(label) = self.labels.get(&target_pc).copied()
                {
                    if let Some(condition) = condition {
                        self.condition(condition, label)?;
                    } else {
                        dynasm!(self.code; .arch aarch64; b =>label);
                    }
                    return Ok(());
                }
                let fallthrough = self.code.new_dynamic_label();
                if let Some(condition) = condition {
                    let taken = self.code.new_dynamic_label();
                    self.condition(condition, taken)?;
                    dynasm!(self.code; .arch aarch64; b =>fallthrough; =>taken);
                }
                if matches!(kind, ExitKind::Jump)
                    && let Value::Immediate(target_pc) = target
                    && let Some(label) = self.labels.get(&target_pc)
                {
                    let label = *label;
                    dynasm!(self.code; .arch aarch64; b =>label);
                } else if kind == ExitKind::Call {
                    let target = self.read(target, 16)?;
                    self.store64(target, Frame::PC);
                    self.constant(30, instruction.next_pc());
                    self.exit_saved(kind);
                } else {
                    self.exit(kind, target)?;
                }
                self.code.dynamic_label(fallthrough);
            }
        }
        Ok(())
    }

    fn binary(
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

    fn condition(&mut self, condition: Condition, taken: DynamicLabel) -> Result<(), CompileError> {
        match condition {
            Condition::A64(condition) => self.native_condition(condition, taken),
            Condition::Zero {
                register,
                wide,
                nonzero,
            } => {
                let register = self.read(Value::Register(register), 16)?;
                match (wide, nonzero) {
                    (true, false) => dynasm!(self.code; .arch aarch64; cbz X(register), =>taken),
                    (true, true) => dynasm!(self.code; .arch aarch64; cbnz X(register), =>taken),
                    (false, false) => dynasm!(self.code; .arch aarch64; cbz W(register), =>taken),
                    (false, true) => dynasm!(self.code; .arch aarch64; cbnz W(register), =>taken),
                }
            }
            Condition::Bit {
                register,
                bit,
                nonzero,
            } => {
                let register = self.read(Value::Register(register), 16)?;
                if nonzero {
                    dynasm!(self.code; .arch aarch64; tbnz X(register), u32::from(bit), =>taken);
                } else {
                    dynasm!(self.code; .arch aarch64; tbz X(register), u32::from(bit), =>taken);
                }
            }
            Condition::X64(condition) => self.x64_condition(condition, taken)?,
        }
        Ok(())
    }

    fn native_condition(&mut self, condition: u8, taken: DynamicLabel) {
        match condition {
            0 => dynasm!(self.code; .arch aarch64; b.eq =>taken),
            1 => dynasm!(self.code; .arch aarch64; b.ne =>taken),
            2 => dynasm!(self.code; .arch aarch64; b.cs =>taken),
            3 => dynasm!(self.code; .arch aarch64; b.cc =>taken),
            4 => dynasm!(self.code; .arch aarch64; b.mi =>taken),
            5 => dynasm!(self.code; .arch aarch64; b.pl =>taken),
            6 => dynasm!(self.code; .arch aarch64; b.vs =>taken),
            7 => dynasm!(self.code; .arch aarch64; b.vc =>taken),
            8 => dynasm!(self.code; .arch aarch64; b.hi =>taken),
            9 => dynasm!(self.code; .arch aarch64; b.ls =>taken),
            10 => dynasm!(self.code; .arch aarch64; b.ge =>taken),
            11 => dynasm!(self.code; .arch aarch64; b.lt =>taken),
            12 => dynasm!(self.code; .arch aarch64; b.gt =>taken),
            13 => dynasm!(self.code; .arch aarch64; b.le =>taken),
            _ => dynasm!(self.code; .arch aarch64; b =>taken),
        }
    }

    fn x64_condition(&mut self, condition: u8, taken: DynamicLabel) -> Result<(), CompileError> {
        // 当前直通条件仅接受本基本块内已经产生的 NZCV，入口条件不猜测。
        let kind = self
            .known_flags
            .ok_or(CompileError::Unsupported("x64 incoming deferred condition"))?;
        let carry = if kind == Binary::Sub { 3 } else { 2 };
        match condition {
            0 => self.native_condition(6, taken),
            1 => self.native_condition(7, taken),
            2 => {
                if matches!(kind, Binary::Add | Binary::Sub) {
                    self.native_condition(carry, taken);
                }
            }
            3 => {
                if matches!(kind, Binary::Add | Binary::Sub) {
                    self.native_condition(carry ^ 1, taken);
                } else {
                    dynasm!(self.code; .arch aarch64; b =>taken);
                }
            }
            4 => self.native_condition(0, taken),
            5 => self.native_condition(1, taken),
            6 => {
                if matches!(kind, Binary::Add | Binary::Sub) {
                    self.native_condition(carry, taken);
                }
                self.native_condition(0, taken);
            }
            7 => {
                let skip = self.code.new_dynamic_label();
                if matches!(kind, Binary::Add | Binary::Sub) {
                    self.native_condition(carry, skip);
                }
                self.native_condition(1, taken);
                self.code.dynamic_label(skip);
            }
            8 => self.native_condition(4, taken),
            9 => self.native_condition(5, taken),
            10 | 11 => {
                dynasm!(self.code; .arch aarch64; eor x16, x21, x21, LSR 4; eor x16, x16, x16, LSR 2; eor x16, x16, x16, LSR 1);
                if condition == 10 {
                    dynasm!(self.code; .arch aarch64; tbz x16, 0, =>taken);
                } else {
                    dynasm!(self.code; .arch aarch64; tbnz x16, 0, =>taken);
                }
            }
            12 => self.native_condition(11, taken),
            13 => self.native_condition(10, taken),
            14 => self.native_condition(13, taken),
            15 => self.native_condition(12, taken),
            _ => return Err(CompileError::Unsupported("x64 condition code")),
        }
        Ok(())
    }

    fn exit(&mut self, kind: ExitKind, target: Value) -> Result<(), CompileError> {
        let target = self.read(target, 16)?;
        self.store64(target, Frame::PC);
        self.exit_saved(kind);
        Ok(())
    }

    fn exit_saved(&mut self, kind: ExitKind) {
        self.constant(17, kind as u64);
        self.store64(17, Frame::EXIT_KIND);
        let stop = self.stop;
        dynasm!(self.code; .arch aarch64; b =>stop);
    }
}
