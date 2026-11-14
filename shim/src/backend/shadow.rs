//! x64 产物的基址影子：把收益最大的两个 guest 基址寄存器加上窗口基址后放进
//! x29/x30（x64 现场与其余发射都不使用这两个原生寄存器），`[基址 + 位移]`、
//! `[基址 + 索引]` 不再先做一次窗口加法。影子按需装入：IR 上的前向必达分析找出
//! 每条访存指令开头影子是否仍与基址一致，不一致才在该指令开头装入，等于用一次
//! 装入替代原来那次窗口加法，此后同一基址的访存都省掉一条指令。发射完成后再按
//! 真实机器码做同样的必达分析，任何读取点上影子可能过期就放弃影子重新发射。
mod machine;
#[cfg(test)]
mod tests;

use super::Compiler;
use crate::ir::*;
use dynasmrt::DynasmApi;
use std::collections::HashMap;

const REGISTERS: [u8; 2] = [29, 30];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Shadows {
    /// 第 k 项是 `REGISTERS[k]` 所影射的 x64 GPR。
    bases: [Option<u8>; 2],
    /// 每条指令开头需要装入的影子（位 k）。
    load: Vec<u8>,
    /// 每条指令的访存可以使用的影子（位 k）：开头已有效或刚装入。
    usable: Vec<u8>,
    /// 正在发射的指令下标。
    position: usize,
}

impl Shadows {
    pub(super) fn is_empty(&self) -> bool {
        self.bases == [None; 2]
    }

    fn pairs(&self) -> impl Iterator<Item = (usize, u8, u8)> + '_ {
        (0..2).filter_map(move |k| self.bases[k].map(|base| (k, base, REGISTERS[k])))
    }

    /// `ADD Xshadow, X27, Xbase`：装入影子的唯一编码。
    fn load_word(base: u8, register: u8) -> u32 {
        0x8b00_0000 | (u32::from(base) << 16) | (27 << 5) | u32::from(register)
    }

    /// `entries` 是前驱之外还能从产物外进入的 guest PC（区域入口、调用续点、
    /// 原子续点）；影子在那里视为未装入。
    pub(super) fn plan(instructions: &[Instruction], entries: &[u64]) -> Self {
        let uses: Vec<u16> = instructions
            .iter()
            .map(|instruction| Self::uses(&instruction.operation))
            .collect();
        if uses.iter().all(|&set| set == 0) {
            return Self::default();
        }
        let index: HashMap<u64, usize, foldhash::fast::FixedState> = instructions
            .iter()
            .enumerate()
            .map(|(position, instruction)| (instruction.pc, position))
            .collect();
        let writes: Vec<u16> = instructions
            .iter()
            .map(|instruction| Self::writes(&instruction.operation))
            .collect();
        let successors: Vec<[Option<usize>; 2]> = instructions
            .iter()
            .map(|instruction| Self::successors(instruction, &index))
            .collect();
        // 前向必达：指令开头某基址的影子有效，当且仅当所有前驱结束时都有效。
        let mut fresh = vec![u16::MAX; instructions.len()];
        for pc in entries {
            if let Some(&position) = index.get(pc) {
                fresh[position] = 0;
            }
        }
        // 栈顶先弹出低地址，前向传播大多一遍到达不动点。
        let mut pending: Vec<usize> = (0..instructions.len()).rev().collect();
        while let Some(position) = pending.pop() {
            let out = (fresh[position] | uses[position]) & !writes[position];
            for &next in successors[position].iter().flatten() {
                let merged = fresh[next] & out;
                if merged != fresh[next] {
                    fresh[next] = merged;
                    pending.push(next);
                }
            }
        }
        // 装入只替代该处原有的窗口加法；收益来自开头已有效的访存，按循环深度加权。
        let weights = Self::weights(&successors);
        let mut score = [0i64; 16];
        for (position, weight) in weights.iter().enumerate() {
            for (base, value) in score.iter_mut().enumerate() {
                if uses[position] & fresh[position] & (1 << base) != 0 {
                    *value += weight;
                }
            }
        }
        let mut order: Vec<_> = (0..16u8)
            .filter(|&base| score[usize::from(base)] > 0)
            .collect();
        order.sort_by_key(|&base| std::cmp::Reverse(score[usize::from(base)]));
        let mut bases = [None; 2];
        for (slot, base) in bases.iter_mut().zip(order) {
            *slot = Some(base);
        }
        let mask = |set: u16| {
            (0..2).fold(0u8, |bits, k| match bases[k] {
                Some(base) if set & (1 << base) != 0 => bits | 1 << k,
                _ => bits,
            })
        };
        let load = (0..instructions.len())
            .map(|position| mask(uses[position] & !fresh[position]))
            .collect();
        let usable = uses.iter().map(|&set| mask(set)).collect();
        Self {
            bases,
            load,
            usable,
            position: 0,
        }
    }

    /// 区域内向后的转移界出一个循环；嵌套越深权重越大。
    fn weights(successors: &[[Option<usize>; 2]]) -> Vec<i64> {
        let mut depth = vec![0i32; successors.len() + 1];
        for (position, next) in successors.iter().enumerate() {
            for &next in next.iter().flatten() {
                if next <= position {
                    depth[next] += 1;
                    depth[position + 1] -= 1;
                }
            }
        }
        let mut nesting = 0;
        (0..successors.len())
            .map(|position| {
                nesting += depth[position];
                1i64 << (3 * nesting.clamp(0, 3))
            })
            .collect()
    }

    /// 区域内的 guest 后继：直接转移的目标与顺序执行的下一条；其余出口离开区域。
    fn successors(
        instruction: &Instruction,
        index: &HashMap<u64, usize, foldhash::fast::FixedState>,
    ) -> [Option<usize>; 2] {
        let (target, falls_through) = match instruction.operation {
            Operation::Exit {
                kind: ExitKind::Jump,
                target,
                condition,
            } => (Some(target), condition.is_some()),
            Operation::Exit { .. } => (None, false),
            Operation::X64Jump {
                target: Operand::Value(target),
            }
            | Operation::X64Call {
                target: Operand::Value(target),
            } => (Some(target), false),
            Operation::X64Jump { .. } | Operation::X64Call { .. } | Operation::X64Return { .. } => {
                (None, false)
            }
            _ => (None, true),
        };
        let target = match target {
            Some(Value::Immediate(target)) => index.get(&target).copied(),
            _ => None,
        };
        let next = falls_through
            .then(|| index.get(&instruction.next_pc()).copied())
            .flatten();
        [target, next]
    }

    /// 普通 GPR 基址、无 32 位截断与段基址的地址才使用影子。
    fn candidate(address: &Address) -> Option<u8> {
        match address.base {
            Value::Register(Register::Gpr(base))
                if base < 16 && !address.address32 && address.segment.is_none() =>
            {
                Some(base)
            }
            _ => None,
        }
    }

    /// 用影子能省掉窗口加法的基址（位 n = GPR n）。`[X27, Xn]` 已是一条指令的
    /// 普通载入/存储不计；会先改写基址或在指令内循环的栈、串、原子形式不使用影子。
    fn uses(operation: &Operation) -> u16 {
        let mut bases = 0;
        match operation {
            Operation::Load {
                address: MemoryAddress::Offset(address),
                ..
            }
            | Operation::Store {
                address: MemoryAddress::Offset(address),
                ..
            }
            | Operation::Prefetch { address, .. } => {
                if let Some(base) = Self::candidate(address)
                    && (address.displacement != 0 || address.index.is_some())
                {
                    bases |= 1 << base;
                }
            }
            Operation::Binary { left, right, .. } | Operation::X64Multiply { left, right, .. } => {
                bases = Self::memory_base(left) | Self::memory_base(right);
            }
            Operation::X64Shift {
                destination: operand,
                ..
            }
            | Operation::X64Rotate {
                destination: operand,
                ..
            }
            | Operation::X64Unary {
                destination: operand,
                ..
            }
            | Operation::X64Set {
                destination: operand,
                ..
            }
            | Operation::X64Crc32 {
                source: operand, ..
            }
            | Operation::X64BitCount {
                source: operand, ..
            }
            | Operation::X64Cmov {
                source: operand, ..
            }
            | Operation::X64Jump { target: operand } => bases = Self::memory_base(operand),
            Operation::Vector(vector) => {
                if let Some(address) = Self::vector_address(vector) {
                    bases = Self::memory_base(&Operand::Memory(address));
                }
            }
            Operation::SimdMemory {
                address: MemoryAddress::Offset(address),
                ..
            } => bases = Self::memory_base(&Operand::Memory(*address)),
            _ => {}
        }
        bases
    }

    fn memory_base(operand: &Operand) -> u16 {
        match operand {
            Operand::Memory(address) => Self::candidate(address).map_or(0, |base| 1 << base),
            Operand::Value(_) => 0,
        }
    }

    fn vector_address(vector: &VectorOp) -> Option<Address> {
        let source = match *vector {
            VectorOp::PackedConvert { source, .. }
            | VectorOp::Duplicate { source, .. }
            | VectorOp::Broadcast { source, .. }
            | VectorOp::PermuteWithin { source, .. }
            | VectorOp::Permute32 { source, .. }
            | VectorOp::Permute64 { source, .. }
            | VectorOp::Convert { source, .. }
            | VectorOp::ToInteger { source, .. }
            | VectorOp::ToPackedInteger { source, .. }
            | VectorOp::Shuffle { source, .. }
            | VectorOp::CryptoUnary { source, .. }
            | VectorOp::Unary { source, .. }
            | VectorOp::FpUnary { source, .. }
            | VectorOp::Round { source, .. }
            | VectorOp::Widen { source, .. }
            | VectorOp::Permute128 { right: source, .. }
            | VectorOp::Insert128 { right: source, .. }
            | VectorOp::Compare { right: source, .. }
            | VectorOp::Predicate { right: source, .. }
            | VectorOp::MinMax { right: source, .. }
            | VectorOp::Binary { right: source, .. }
            | VectorOp::CryptoBinary { right: source, .. }
            | VectorOp::Hash { right: source, .. }
            | VectorOp::FpBinary { right: source, .. }
            | VectorOp::DotProduct { right: source, .. }
            | VectorOp::Select { right: source, .. }
            | VectorOp::Test { right: source, .. } => source,
            VectorOp::Extract128 {
                destination: VectorDestination::Memory(address),
                ..
            }
            | VectorOp::MaskMemory { address, .. }
            | VectorOp::PartialMemory { address, .. } => return Some(address),
            _ => return None,
        };
        match source {
            VectorSource::Memory { address, .. } => Some(address),
            VectorSource::Register(_) => None,
        }
    }

    /// 可能改写的 x64 GPR（位 n = GPR n）。只决定在哪里重算；漏报由发射后的
    /// 机器码校验兜底（校验失败即放弃影子），未列出的整数形式按全部改写处理。
    fn writes(operation: &Operation) -> u16 {
        const RAX: u16 = 1;
        const RCX: u16 = 1 << 1;
        const RDX: u16 = 1 << 2;
        const RBX: u16 = 1 << 3;
        const RSP: u16 = 1 << 4;
        const RBP: u16 = 1 << 5;
        const STRING: u16 = RAX | RCX | 1 << 6 | 1 << 7;
        let register = |register: &Register| match *register {
            Register::Gpr(index) | Register::HighByte(index) if index < 16 => 1 << index,
            _ => 0,
        };
        let operand = |operand: &Operand| match operand {
            Operand::Value(Value::Register(value)) => register(value),
            _ => 0,
        };
        match operation {
            Operation::Move { destination, .. }
            | Operation::Extend { destination, .. }
            | Operation::Address { destination, .. }
            | Operation::Load { destination, .. }
            | Operation::X64Cmov { destination, .. }
            | Operation::X64Crc32 { destination, .. }
            | Operation::X64BitCount { destination, .. }
            | Operation::X64Bmi { destination, .. }
            | Operation::X64ShiftX { destination, .. }
            | Operation::X64Byteswap { destination, .. }
            | Operation::X64BitPermute { destination, .. } => register(destination),
            Operation::Binary { destination, .. } => match destination {
                Some(BinaryDestination::Register(destination)) => register(destination),
                _ => 0,
            },
            Operation::X64Shift { destination, .. }
            | Operation::X64Rotate { destination, .. }
            | Operation::X64Unary { destination, .. }
            | Operation::X64Set { destination, .. }
            | Operation::X64CarryBinary { destination, .. }
            | Operation::X64DoubleShift { destination, .. }
            | Operation::X64BitTest { destination, .. }
            | Operation::X64Movbe { destination, .. } => operand(destination),
            Operation::X64Xadd {
                destination,
                source,
                ..
            }
            | Operation::X64Xchg {
                destination,
                source,
                ..
            } => operand(destination) | register(source),
            Operation::X64Cmpxchg { destination, .. } => operand(destination) | RAX,
            Operation::X64Multiply { destination, .. } => {
                destination.as_ref().map_or(RAX | RDX, register)
            }
            Operation::X64Mulx { high, low, .. } => register(high) | register(low),
            Operation::X64Divide { .. }
            | Operation::X64Rdtsc
            | Operation::X64Xgetbv
            | Operation::X64SignFill { .. }
            | Operation::X64Cmpxchg8b { .. }
            | Operation::X64Cmpxchg16b { .. } => RAX | RDX,
            Operation::X64Cpuid => RAX | RBX | RCX | RDX,
            Operation::Vector(
                VectorOp::ToInteger { destination, .. }
                | VectorOp::ToGeneral { destination, .. }
                | VectorOp::Mask { destination, .. },
            ) => register(destination),
            Operation::Vector(VectorOp::ExtractGeneral { destination, .. }) => operand(destination),
            Operation::Vector(_) => 0,
            Operation::X64Pop { destination, .. } => RSP | operand(destination),
            Operation::X64Push { .. }
            | Operation::X64PushFlags { .. }
            | Operation::X64PopFlags { .. }
            | Operation::X64Call { .. }
            | Operation::X64Return { .. } => RSP,
            Operation::X64Leave { .. } => RSP | RBP,
            Operation::X64String { .. } | Operation::X64CompareString { .. } => STRING,
            Operation::Store { .. }
            | Operation::Prefetch { .. }
            | Operation::X64Jump { .. }
            | Operation::X64LockedUnary { .. }
            | Operation::X64LockedCarry { .. }
            | Operation::X64LockedBinary { .. }
            | Operation::X64DirectionFlag { .. }
            | Operation::X64ZeroUpper { .. }
            | Operation::Vex { .. }
            | Operation::VexMemory { .. }
            | Operation::SimdMemory { .. }
            | Operation::Mmx(_)
            | Operation::X87(_)
            | Operation::Pause
            | Operation::Nop
            | Operation::Exit { .. } => 0,
            _ => u16::MAX,
        }
    }

    /// 发射后的机器码中，每个读取影子的字之前影子都已在所有路径上装入且未被改写。
    pub(super) fn verify(&self, code: &[u8], entries: &[u32]) -> bool {
        let words: Vec<u32> = code
            .as_chunks::<4>()
            .0
            .iter()
            .map(|word| u32::from_le_bytes(*word))
            .collect();
        let effects: Vec<_> = words.iter().map(|&word| machine::effect(word)).collect();
        let active = self.pairs().fold(0u8, |mask, (k, _, _)| mask | 1 << k);
        let mut state: Vec<Option<u8>> = vec![None; words.len()];
        let mut pending = Vec::new();
        let meet = |state: &mut Vec<Option<u8>>, pending: &mut Vec<usize>, at: i64, valid: u8| {
            let Some(slot) = usize::try_from(at).ok().and_then(|at| state.get_mut(at)) else {
                return;
            };
            let next = slot.map_or(valid, |old| old & valid);
            if *slot != Some(next) {
                *slot = Some(next);
                pending.push(at as usize);
            }
        };
        for &entry in entries {
            meet(&mut state, &mut pending, i64::from(entry / 4), 0);
        }
        for (position, effect) in effects.iter().enumerate() {
            if let Some(offset) = effect.address {
                meet(&mut state, &mut pending, position as i64 + offset / 4, 0);
            }
        }
        while let Some(position) = pending.pop() {
            let effect = effects[position];
            let mut valid = state[position].expect("reached word");
            if effect.reads & !(valid & active) != 0 {
                return false;
            }
            for (k, base, register) in self.pairs() {
                if words[position] == Self::load_word(base, register) {
                    valid |= 1 << k;
                } else if effect.writes & (1 << base | 1 << register) != 0 {
                    valid &= !(1 << k);
                }
            }
            if effect.falls_through {
                meet(&mut state, &mut pending, position as i64 + 1, valid);
            }
            if let Some(offset) = effect.branch {
                meet(
                    &mut state,
                    &mut pending,
                    position as i64 + offset / 4,
                    valid,
                );
            }
        }
        true
    }
}

impl Compiler {
    /// 访存地址的影子原生寄存器；只在规划允许本指令使用该影子时给出。
    pub(super) fn shadow_of(&self, address: &Address) -> Option<u8> {
        let base = Shadows::candidate(address)?;
        let shadows = &self.shadows;
        let usable = shadows.usable.get(shadows.position).copied().unwrap_or(0);
        shadows.pairs().find_map(|(k, shadowed, register)| {
            (shadowed == base && usable & (1 << k) != 0).then_some(register)
        })
    }

    /// 指令开头：装入本指令要用、此刻可能过期的影子。位于指令开头的恢复点内，
    /// 被打断时整条指令重做。
    pub(super) fn shadow_load(&mut self, position: usize) {
        self.shadows.position = position;
        let load = self.shadows.load.get(position).copied().unwrap_or(0);
        let words: Vec<u32> = self
            .shadows
            .pairs()
            .filter(|(k, _, _)| load & (1 << k) != 0)
            .map(|(_, base, register)| Shadows::load_word(base, register))
            .collect();
        for word in words {
            self.code.push_u32(word);
        }
    }
}
