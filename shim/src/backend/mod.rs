//! 共享 A64 发射器，产生与进程地址无关的代码和精确 guest PC 区间。
#![forbid(unsafe_code)]

use crate::{
    frontend::{self, DecodeError},
    ir::*,
    recovery::{BinaryCompletion, Binding, Layout, Location, NativeState, Pc, RecoveryError},
    source::{Isa, Source},
    state::Frame,
};
use dynasm::dynasm;
use dynasmrt::{DynamicLabel, DynasmApi, DynasmLabelApi, VecAssembler, aarch64::Aarch64Relocation};
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatePoint {
    pub start: u32,
    pub end: u32,
    pub pc: Pc,
    pub layout: u32,
    /// 只标记真正的 guest 访存指令，不包含读取内部状态帧的前导代码。
    pub memory: bool,
}

pub struct Artifact {
    source: Source,
    code: Vec<u8>,
    points: Vec<StatePoint>,
    instruction_count: usize,
    layouts: Vec<Layout>,
}

impl Artifact {
    #[cfg(all(
        test,
        target_arch = "aarch64",
        any(target_os = "android", target_os = "linux")
    ))]
    pub(crate) fn with_trap(&self, offset: usize) -> Self {
        assert!(offset.is_multiple_of(4) && offset + 4 <= self.code.len());
        let mut code = self.code.clone();
        code[offset..offset + 4].copy_from_slice(&0xd420_0000u32.to_le_bytes());
        Self {
            source: self.source.clone(),
            code,
            points: self.points.clone(),
            instruction_count: self.instruction_count,
            layouts: self.layouts.clone(),
        }
    }
    pub fn source(&self) -> &Source {
        &self.source
    }
    pub fn code(&self) -> &[u8] {
        &self.code
    }
    pub fn state_points(&self) -> &[StatePoint] {
        &self.points
    }
    pub fn layouts(&self) -> &[Layout] {
        &self.layouts
    }
    pub fn recover(
        &self,
        offset: u32,
        native: &NativeState,
        saved: &Frame,
    ) -> Result<Frame, RecoveryError> {
        if saved.isa() != self.source.isa() {
            return Err(RecoveryError::Isa);
        }
        let index = self
            .points
            .partition_point(|point| point.start <= offset)
            .checked_sub(1)
            .ok_or(RecoveryError::Pc)?;
        let point = &self.points[index];
        if offset >= point.end {
            return Err(RecoveryError::Pc);
        }
        self.layouts[point.layout as usize].recover(point.pc, native, saved)
    }
    pub fn instruction_count(&self) -> usize {
        self.instruction_count
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CompileError {
    #[error(transparent)]
    Decode(#[from] DecodeError),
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
    layouts: HashMap<Layout, u32>,
    active_pc: Pc,
    active_layout: u32,
    active_memory: bool,
    active_start: u32,
    sp_aligned: bool,
    sp_faults: Vec<(DynamicLabel, u64, u8)>,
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
        let targets: BTreeSet<_> = instructions
            .iter()
            .filter_map(|instruction| match instruction.operation {
                Operation::Exit {
                    kind: ExitKind::Jump,
                    target: Value::Immediate(target),
                    ..
                } if instructions
                    .binary_search_by_key(&target, |instruction| instruction.pc)
                    .is_ok() =>
                {
                    Some(target)
                }
                _ => None,
            })
            .collect();
        let labels = targets
            .into_iter()
            .map(|pc| (pc, code.new_dynamic_label()))
            .collect();
        let mut compiler = Self {
            code,
            labels,
            points: Vec::new(),
            isa: source.isa(),
            stop,
            known_flags: None,
            layouts: HashMap::from([(Layout::default(), 0)]),
            active_pc: Pc::Guest(source.start()),
            active_layout: 0,
            active_memory: false,
            active_start: 0,
            sp_aligned: false,
            sp_faults: Vec::new(),
        };
        for instruction in &instructions {
            // 只为真实块内分支目标创建标签，不为每条普通指令建树节点。
            if let Some(label) = compiler.labels.get(&instruction.pc).copied() {
                compiler.code.dynamic_label(label);
                compiler.known_flags = None;
                compiler.sp_aligned = false;
            }
            compiler.checkpoint(Pc::Guest(instruction.pc), 0, false);
            compiler.emit(instruction)?;
        }
        compiler.checkpoint(Pc::Guest(source.end()), 0, false);
        compiler.exit(ExitKind::Fallthrough, Value::Immediate(source.end()), 0)?;
        for (label, pc, length) in std::mem::take(&mut compiler.sp_faults) {
            compiler.checkpoint(Pc::Guest(pc), 0, false);
            compiler.code.dynamic_label(label);
            compiler.exit(ExitKind::StackAlignment, Value::Immediate(pc), length)?;
        }
        compiler.checkpoint(Pc::Exit, 0, false);
        compiler.code.dynamic_label(stop);
        let entry = Frame::ENTRY;
        // 原生返回地址在 Frame，不从 guest LR 或地址高位猜测。
        dynasm!(compiler.code; .arch aarch64; ldr x17, [x28, entry]; br x17);
        compiler.flush();
        let mut layouts: Vec<_> = compiler.layouts.into_iter().collect();
        layouts.sort_unstable_by_key(|(_, index)| *index);
        let layouts = layouts.into_iter().map(|(layout, _)| layout).collect();
        let code = compiler
            .code
            .finalize()
            .map_err(|e| CompileError::Relocation(e.to_string()))?;
        Ok(Artifact {
            source,
            code,
            points: compiler.points,
            instruction_count: instructions.len(),
            layouts,
        })
    }

    fn offset(&self) -> u32 {
        self.code.offset().0 as u32
    }

    fn flush(&mut self) {
        let end = self.offset();
        if end > self.active_start {
            self.points.push(StatePoint {
                start: self.active_start,
                end,
                pc: self.active_pc,
                layout: self.active_layout,
                memory: self.active_memory,
            });
        }
        self.active_start = end;
    }

    fn checkpoint(&mut self, pc: Pc, layout: u32, memory: bool) {
        if self.active_pc == pc && self.active_layout == layout && self.active_memory == memory {
            return;
        }
        self.flush();
        self.active_pc = pc;
        self.active_layout = layout;
        self.active_memory = memory;
    }

    fn layout(&mut self, layout: Layout) -> u32 {
        let next = self.layouts.len() as u32;
        *self.layouts.entry(layout).or_insert(next)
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

    fn address(&mut self, address: Address, base: u8) -> Result<(), CompileError> {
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
    fn mapped_address(
        &mut self,
        address: Address,
        width: Width,
        instruction: &Instruction,
    ) -> Result<u32, CompileError> {
        let base = self.read(address.base, 16)?;
        if address.base == Value::Register(Register::Sp) && !self.sp_aligned {
            let fault = self.code.new_dynamic_label();
            // 保留 NZCV，检查原始逻辑 SP，而不是加位移后的有效地址。
            dynasm!(self.code; .arch aarch64; and x17, X(base), 15; cbnz x17, =>fault);
            self.sp_faults
                .push((fault, instruction.pc, instruction.length));
            self.sp_aligned = true;
        }
        let scale = u32::from(width.bits() / 8);
        if address.index.is_none()
            && !address.address32
            && address.segment.is_none()
            && let Ok(offset) = u32::try_from(address.displacement)
            && offset.is_multiple_of(scale)
            && offset / scale < 4096
        {
            dynasm!(self.code; .arch aarch64; add x16, x27, X(base));
            return Ok(offset);
        }
        self.address(address, base)?;
        dynasm!(self.code; .arch aarch64; add x16, x27, x16);
        Ok(0)
    }

    fn emit(&mut self, instruction: &Instruction) -> Result<(), CompileError> {
        match instruction.operation {
            Operation::Nop => {}
            Operation::A64 {
                word,
                registers,
                reads,
                writes,
            } => self.native(instruction, word, registers, reads, writes)?,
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
                let base = self.read(address.base, 16)?;
                self.address(address, base)?;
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
                let offset = self.mapped_address(address, width, instruction)?;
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
                self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                match width {
                    Width::Byte => dynasm!(self.code; .arch aarch64; ldrb W(target), [x16, offset]),
                    Width::Half => dynasm!(self.code; .arch aarch64; ldrh W(target), [x16, offset]),
                    Width::Word => dynasm!(self.code; .arch aarch64; ldr W(target), [x16, offset]),
                    Width::Double => {
                        dynasm!(self.code; .arch aarch64; ldr X(target), [x16, offset])
                    }
                }
                // 真正的访存已经成功，不能通过重读 guest 内存恢复。
                // 保留/部分目的尚未写回时，结果仍在 scratch x17。
                let layout = if target == 17 {
                    let location =
                        if self.isa == Isa::X64 && matches!(width, Width::Byte | Width::Half) {
                            let Register::Gpr(original) = destination else {
                                return Err(CompileError::Register);
                            };
                            Location::Low {
                                hardware: target,
                                original,
                                width,
                            }
                        } else {
                            Location::Hardware(target)
                        };
                    self.layout(Layout {
                        bindings: vec![Binding {
                            register: destination,
                            location,
                        }],
                        complete_binary: None,
                    })
                } else {
                    0
                };
                self.checkpoint(Pc::Guest(instruction.next_pc()), layout, false);
                if ordering == Ordering::X64Tso {
                    dynasm!(self.code; .arch aarch64; dmb ish);
                }
                if target == 17 {
                    self.write(destination, target, width)?;
                    self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                }
            }
            Operation::Store {
                source,
                address,
                width,
                ordering,
            } => {
                let offset = self.mapped_address(address, width, instruction)?;
                let source = self.read(source, 17)?;
                if ordering == Ordering::X64Tso {
                    dynasm!(self.code; .arch aarch64; dmb ish);
                }
                self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                match width {
                    Width::Byte => dynasm!(self.code; .arch aarch64; strb W(source), [x16, offset]),
                    Width::Half => dynasm!(self.code; .arch aarch64; strh W(source), [x16, offset]),
                    Width::Word => dynasm!(self.code; .arch aarch64; str W(source), [x16, offset]),
                    Width::Double => {
                        dynasm!(self.code; .arch aarch64; str X(source), [x16, offset])
                    }
                }
                self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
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
            } => {
                let layout = self.layout(Layout {
                    bindings: Vec::new(),
                    complete_binary: Some(BinaryCompletion {
                        kind,
                        destination,
                        left,
                        right,
                        width,
                        flags,
                    }),
                });
                self.checkpoint(Pc::Guest(instruction.next_pc()), layout, false);
                self.binary(kind, destination, left, right, width, flags)?;
            }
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
                    let layout = self.layout(Layout {
                        bindings: vec![Binding {
                            register: Register::Gpr(30),
                            location: Location::Constant(instruction.next_pc()),
                        }],
                        complete_binary: None,
                    });
                    self.checkpoint(Pc::Target, layout, false);
                    self.constant(30, instruction.next_pc());
                    self.exit_saved(kind, instruction.length);
                } else {
                    self.exit(kind, target, instruction.length)?;
                }
                self.code.dynamic_label(fallthrough);
            }
        }
        self.sp_alignment_after(&instruction.operation);
        Ok(())
    }

    fn sp_alignment_after(&mut self, operation: &Operation) {
        match operation {
            Operation::Binary {
                destination: Some(Register::Sp),
                kind: Binary::Add | Binary::Sub,
                left: Value::Register(Register::Sp),
                right: Value::Immediate(value),
                ..
            } if value.is_multiple_of(16) => {}
            Operation::Move {
                destination: Register::Sp,
                source,
                ..
            } => {
                self.sp_aligned = match source {
                    Value::Immediate(value) => value.is_multiple_of(16),
                    Value::Register(Register::Zero) => true,
                    Value::Register(Register::Sp) => self.sp_aligned,
                    _ => false,
                };
            }
            Operation::Binary {
                destination: Some(Register::Sp),
                ..
            }
            | Operation::Address {
                destination: Register::Sp,
                ..
            }
            | Operation::Load {
                destination: Register::Sp,
                ..
            }
            | Operation::TlsRead {
                destination: Register::Sp,
                ..
            } => self.sp_aligned = false,
            Operation::A64 {
                registers, writes, ..
            } if registers.iter().enumerate().any(|(index, register)| {
                *register == Some(Register::Sp) && writes & (1 << index) != 0
            }) =>
            {
                self.sp_aligned = false
            }
            _ => {}
        }
    }

    fn native(
        &mut self,
        instruction: &Instruction,
        word: u32,
        registers: [Option<Register>; 4],
        reads: u8,
        writes: u8,
    ) -> Result<(), CompileError> {
        let mut mappings = Vec::<(Register, u8, bool, bool)>::new();
        let touched = registers
            .iter()
            .flatten()
            .fold(0u32, |mask, register| match register {
                Register::Gpr(index) if !Self::reserved(*index) => mask | (1 << index),
                _ => mask,
            });
        let mut candidates = [
            16, 17, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 19, 20, 21, 22, 23, 24,
            25, 26, 29, 30,
        ]
        .into_iter()
        .filter(|index| touched & (1 << index) == 0);
        let mut patched = word;
        for (slot, register) in registers.into_iter().enumerate() {
            let Some(register) = register else {
                continue;
            };
            if !matches!(register, Register::Sp)
                && !matches!(register,Register::Gpr(index) if Self::reserved(index))
            {
                continue;
            }
            let index = if let Some(index) = mappings
                .iter()
                .position(|(logical, _, _, _)| *logical == register)
            {
                index
            } else {
                let physical = candidates.next().ok_or(CompileError::Register)?;
                mappings.push((register, physical, false, false));
                mappings.len() - 1
            };
            mappings[index].2 |= reads & (1 << slot) != 0;
            mappings[index].3 |= writes & (1 << slot) != 0;
            let shift = [0, 5, 16, 10][slot];
            patched = (patched & !(31 << shift)) | (u32::from(mappings[index].1) << shift);
        }
        if mappings.is_empty() {
            self.code.push_u32(word);
            return Ok(());
        }
        let mut before = Layout::default();
        for (_, physical, _, _) in &mappings {
            if !Self::reserved(*physical) {
                self.store64(*physical, Frame::register_offset(*physical));
                before.bindings.push(Binding {
                    register: Register::Gpr(*physical),
                    location: Location::Frame(Register::Gpr(*physical)),
                });
                let layout = self.layout(before.clone());
                self.checkpoint(Pc::Guest(instruction.pc), layout, false);
            }
        }
        for (register, physical, read, _) in &mappings {
            if *read {
                self.load64(*physical, Self::home(*register)?);
            }
        }
        self.code.push_u32(patched);
        let mut after = before.clone();
        for (register, physical, _, write) in &mappings {
            if *write {
                after.bindings.push(Binding {
                    register: *register,
                    location: Location::Hardware(*physical),
                });
            }
        }
        let layout = self.layout(after);
        self.checkpoint(Pc::Guest(instruction.next_pc()), layout, false);
        for (register, physical, _, write) in &mappings {
            if *write {
                self.store64(*physical, Self::home(*register)?);
            }
        }
        let layout = self.layout(before);
        self.checkpoint(Pc::Guest(instruction.next_pc()), layout, false);
        for (_, physical, _, _) in &mappings {
            if !Self::reserved(*physical) {
                self.load64(*physical, Frame::register_offset(*physical));
            }
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    fn home(register: Register) -> Result<u32, CompileError> {
        match register {
            Register::Gpr(index) if index < 31 => Ok(Frame::register_offset(index)),
            Register::Sp => Ok(Frame::SP),
            _ => Err(CompileError::Register),
        }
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

    fn exit(&mut self, kind: ExitKind, target: Value, length: u8) -> Result<(), CompileError> {
        let target = self.read(target, 16)?;
        self.store64(target, Frame::PC);
        self.exit_saved(kind, length);
        Ok(())
    }

    fn exit_saved(&mut self, kind: ExitKind, length: u8) {
        self.constant(17, kind.encode(length));
        self.store64(17, Frame::EXIT);
        self.checkpoint(Pc::Exit, 0, false);
        let stop = self.stop;
        dynasm!(self.code; .arch aarch64; b =>stop);
    }
}
