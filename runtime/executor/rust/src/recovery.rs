//! 原生 PC 对应的架构位置与冷恢复；不读取宿主内存，不分配执行期缓存。
#![forbid(unsafe_code)]

mod atomic;
mod location;
mod vector;
mod x87;
pub use atomic::{X64AtomicCompletion, X64AtomicKind, X64AtomicOutcome};
pub use vector::VectorCompletion;
pub use x87::{X87CacheState, X87Completion};

use crate::{ir::*, source::Isa, state::Frame, target::Target};

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct NativeState {
    pub gpr: [u64; 31],
    pub sp: u64,
    pub pc: u64,
    pub flags: u64,
    pub q: [[u8; 16]; 32],
    pub fpcr: u64,
    pub fpsr: u64,
    /// Linux A64 信号帧中的真实 ESR；缺席不同于值为零，不用于恢复 guest 寄存器。
    pub syndrome: Option<u64>,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Pc {
    Guest(u64),
    /// 控制转移已提交；目标在 Frame.pc，其余已提交效果由布局恢复。
    Target,
    /// 同 Target，但目标在这个原生寄存器中，Frame.pc 尚未写入。
    TargetRegister(u8),
    /// 同 Target，但目标是编译期常数（随产物重定位），Frame.pc 尚未写入。
    TargetConstant(u64),
    /// 同 Target，但目标在这个 guest GPR 的 Frame 原位（保留寄存器），Frame.pc 尚未写入。
    TargetHome(u8),
    /// 冷出口的目标已发布；尚未提交的 syscall/ISB 必须重新到达原指令。
    Exit,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Location {
    Hardware(u8),
    /// 寄存器中是映射地址（窗口基址 + guest 地址），恢复时减去窗口基址。
    GuestAddress(u8),
    /// 寄存器已按常数推进（或尚未推进），恢复值为硬件值加 delta。
    Displaced {
        hardware: u8,
        delta: i64,
    },
    /// A64 原生硬件 SP 已按常数推进（或尚未推进），恢复值为 `(native.sp - window_base) + delta`。
    DisplacedSp(i64),
    /// 虚拟寄存器驻留在原生 Q 的 64 位 lane；读取目标的原始小端字节。
    VectorLane {
        vector: u8,
        lane: u8,
    },
    /// x64 按宽度写入 hardware 中的结果：8/16 位的其余位仍在 original
    /// 对应的硬件寄存器，32 位按 x64 规则零扩展。
    Partial {
        hardware: u8,
        original: u8,
        shift: u8,
        width: Width,
    },
    /// CMOV 的内存读取已成功，条件已捕获为 0/1；恢复只选择寄存器中的值，不能重读内存。
    X64Conditional {
        predicate: u8,
        value: u8,
        original: u8,
        width: Width,
    },
    Frame(Register),
    GuestPc(u64),
    Constant(u64),
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Binding {
    pub register: Register,
    pub location: Location,
}

/// 输入已取得且没有待提交访存的整数操作；从捕获值或已经恢复的当前Frame
/// 完成运算并停在下一条。读源完成后可使用，待写内存的操作在store前不使用。
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BinaryCompletion {
    pub kind: Binary,
    pub destination: Option<Register>,
    pub left: Location,
    pub right: Location,
    pub width: Width,
    pub flags: Flags,
}

/// 融合的 x64 生产者已把结果写入目的，标志只在 NZCV、延迟记录未更新。紧邻的
/// 消费者提交前被打断时，由结果与未改写的右操作数重建这条指令的记录。
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct X64FlagsResult {
    pub kind: Binary,
    pub width: Width,
    pub result: Location,
    pub right: Location,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MmxCompletion {
    pub destination: Option<u8>,
    pub empty: bool,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Layout {
    /// 未列出的寄存器按 ISA 的固定入口契约恢复，避免每点存 31 项。
    pub bindings: Vec<Binding>,
    /// 实际驻留在其它位置的 TLS slot；未列出的 slot 保留 canonical home。
    pub tls: Vec<(Tls, Location)>,
    /// 位 n 表示 Qn 被借用，其 guest 值已保存到同一 Frame.q[n]。
    pub saved_vectors: u32,
    /// 完成记录与 x64 标志结果只在少数布局里出现，放在堆上：内联时每个布局多占
    /// 168 字节，而布局是常驻产物元数据的主要部分。
    pub complete_binary: Option<Box<BinaryCompletion>>,
    pub complete_vector: Option<Box<VectorCompletion>>,
    pub complete_x87: Option<Box<X87Completion>>,
    pub x87_cache: Option<X87CacheState>,
    pub complete_mmx: Option<MmxCompletion>,
    pub complete_atomic: Option<Box<X64AtomicCompletion>>,
    /// 临时改变宿主浮点环境时，在原始 PC 的冷恢复中还原入口值。
    pub fpcr: Option<Location>,
    pub fpsr: Option<Location>,
    /// 原始 PC 表示该操作尚未提交；保留调用方保存的旧延迟记录，不接受
    /// 原生执行到一半的新记录。成功提交点仍使用原生记录。
    pub preserve_deferred: bool,
    /// REP CMPS/SCAS 的访存故障回退到整条指令入口的 RFLAGS：该原生寄存器
    /// 保存入口 Frame.flags，Frame.deferred 保存入口算术记录。控制通知仍取当前迭代。
    pub fault_flags: Option<u8>,
    pub x64_flags: Option<Box<X64FlagsResult>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RecoveryError {
    #[error("恢复现场与产物的 ISA 不一致")]
    Isa,
    #[error("不合法的整数恢复操作")]
    Operation,

    #[error("恢复记录寄存器非法")]
    Register,
    #[error("延迟标志位类型非法")]
    Flags,
    #[error("原生 PC 不在已发布代码的恢复区间内")]
    Pc,
    #[error("非法的执行出口描述")]
    Exit,
    #[error("紧凑恢复表编码损坏")]
    Encoding,
}

impl Layout {
    pub fn recover(
        &self,
        pc: Pc,
        native: &NativeState,
        saved: &Frame,
        target: Target,
    ) -> Result<Frame, RecoveryError> {
        let mut result = saved.clone();
        self.recover_registers(native, saved, target, &mut result)?;
        if let Some(operation) = self.complete_mmx {
            Self::complete_mmx_state(native, &mut result, operation)?;
        }
        if self.complete_atomic.is_none() {
            self.complete_operation(native, saved, &mut result)?;
        }
        if let Some(&operation) = self.complete_vector.as_deref() {
            operation.recover(native, &mut result)?;
        }
        if let Some(cache) = self.x87_cache {
            cache.recover(native, &mut result)?;
        }
        if let Some(&operation) = self.complete_x87.as_deref() {
            operation.recover(native, &mut result)?;
        }
        result.pc = match pc {
            Pc::Guest(pc) | Pc::TargetConstant(pc) => pc,
            Pc::Target => saved.pc,
            Pc::TargetRegister(register) => *native
                .gpr
                .get(usize::from(register))
                .ok_or(RecoveryError::Register)?,
            // 别名写回原位之前，布局把该寄存器绑定在别名载体上；result 已按布局恢复。
            Pc::TargetHome(register) => *result
                .gpr
                .get(usize::from(register))
                .ok_or(RecoveryError::Register)?,
            Pc::Exit => {
                ExitKind::recover_pc(saved.exit, saved.pc).map_err(|_| RecoveryError::Exit)?
            }
        };
        if let Some(&operation) = self.complete_atomic.as_deref() {
            operation.recover(native, &mut result)?;
        }
        Ok(result)
    }

    fn recover_registers(
        &self,
        native: &NativeState,
        saved: &Frame,
        target: Target,
        result: &mut Frame,
    ) -> Result<(), RecoveryError> {
        if saved.isa() == Isa::A64 {
            // DIT 可能已由前面的 guest 指令改变；先接收当前托管现场，
            // 后面的软件整数完成只能覆盖 NZCV，不能恢复成入口旧 DIT。
            result.merge_a64_pstate(native.flags, target.a64_pstate_mask());
            // 生成码运行期间硬件 SP 恒为窗口基址加 guest SP。
            result.sp = native.sp.wrapping_sub(saved.window_base);
            result.deferred = [0; 4];
        }
        // shim_interwork_enter 在 X86 模式下同样加载 16 个 GPR 与 16 个 Q 寄存器，
        // 须按 16 槽回写以保留外层/宿主高 8 槽；Layout::write 仍按 ISA 限制架构写入上限。
        let registers = if saved.isa() == Isa::A64 { 31 } else { 16 };
        for index in 0..registers {
            if !matches!(index, 16 | 17 | 18 | 27 | 28) {
                result.gpr[index] = native.gpr[index];
            }
        }
        // lane 始终来自未修改的 native；不能从即将恢复 guest Q 的 result 取值。
        for binding in &self.bindings {
            let value = binding.location.read(native, saved)?;
            Self::write(binding.register, value, Width::Double, result)?;
        }
        for &(slot, location) in &self.tls {
            result.tls[slot as usize] = location.read(native, saved)?;
        }
        let vectors = if saved.isa() == Isa::A64 { 32 } else { 16 };
        result.q[..vectors].copy_from_slice(&native.q[..vectors]);
        let mut saved_vectors = self.saved_vectors;
        while saved_vectors != 0 {
            let index = saved_vectors.trailing_zeros() as usize;
            result.q[index] = saved.q[index];
            saved_vectors &= saved_vectors - 1;
        }
        result.fpcr = native.fpcr;
        result.fpsr = native.fpsr;
        if let Some(location) = self.fpcr {
            result.fpcr = location.read(native, saved)?;
        }
        if let Some(location) = self.fpsr {
            result.fpsr = location.read(native, saved)?;
        }
        Ok(())
    }

    fn complete_mmx_state(
        native: &NativeState,
        result: &mut Frame,
        operation: MmxCompletion,
    ) -> Result<(), RecoveryError> {
        if operation.empty {
            result.x87_status |= 0xffff_u64 << 32;
            return Ok(());
        }
        result.x87_status &= !((0xffff_u64 << 32) | 0x3800_0000);
        if let Some(destination) = operation.destination {
            if destination >= 8 {
                return Err(RecoveryError::Register);
            }
            let value = native.q.get(15).copied().ok_or(RecoveryError::Register)?;
            let slot = &mut result.x87[usize::from(destination)];
            slot.fill(0);
            slot[..8].copy_from_slice(&value[..8]);
            slot[8..10].copy_from_slice(&0xffff_u16.to_le_bytes());
        }
        Ok(())
    }

    fn complete_operation(
        &self,
        native: &NativeState,
        saved: &Frame,
        result: &mut Frame,
    ) -> Result<(), RecoveryError> {
        if let Some(&operation) = self.complete_binary.as_deref() {
            if (saved.isa() == Isa::A64 && !matches!(operation.width, Width::Word | Width::Double))
                || (operation.flags == Flags::A64 && saved.isa() != Isa::A64)
                || (operation.flags == Flags::X64 && !saved.isa().is_x86_family())
            {
                return Err(RecoveryError::Operation);
            }
            // 输入 GPR 尚未被 guest 结果覆盖；不依赖正在改写的 x19–x22。
            let left = operation.left.read(native, result)?;
            let right = operation.right.read(native, result)?;
            let value = operation.kind.evaluate(operation.width, left, right);
            if let Some(destination) = operation.destination {
                Self::write(destination, value, operation.width, result)?;
            }
            match operation.flags {
                Flags::Preserve if saved.isa() == Isa::A64 => {}
                Flags::Preserve => {
                    result.deferred = [
                        native.gpr[19],
                        native.gpr[20],
                        native.gpr[21],
                        native.gpr[22],
                    ];
                    result
                        .materialize_flags()
                        .map_err(|_| RecoveryError::Flags)?;
                }
                Flags::A64 => result.merge_nzcv(operation.nzcv(left, right, value)),
                Flags::X64 => {
                    result.deferred = [left, right, value, operation.tag()];
                    result
                        .materialize_flags()
                        .map_err(|_| RecoveryError::Flags)?;
                }
            }
        } else if let Some(&flags) = self.x64_flags.as_deref() {
            let mask = flags.width.mask();
            let value = flags.result.read(native, result)? & mask;
            let right = flags.right.read(native, result)? & mask;
            // ADD/SUB 的左操作数由结果与右操作数反推；逻辑运算的标志只取决于结果。
            let (left, right) = match flags.kind {
                Binary::Add => (value.wrapping_sub(right) & mask, right),
                Binary::Sub => (value.wrapping_add(right) & mask, right),
                Binary::And | Binary::Or | Binary::Xor => (value, value),
            };
            result.deferred = [left, right, value, flags.kind.flag_tag(flags.width)];
            result
                .materialize_flags()
                .map_err(|_| RecoveryError::Flags)?;
        } else if saved.isa().is_x86_family() && !self.preserve_deferred {
            result.deferred = [
                native.gpr[19],
                native.gpr[20],
                native.gpr[21],
                native.gpr[22],
            ];
            result
                .materialize_flags()
                .map_err(|_| RecoveryError::Flags)?;
        }
        Ok(())
    }

    fn read(value: Value, frame: &Frame) -> Result<u64, RecoveryError> {
        match value {
            Value::Immediate(value) | Value::GuestPc(value) => Ok(value),
            Value::Register(Register::Zero) => Ok(0),
            Value::Register(Register::Sp) => Ok(frame.sp),
            Value::Register(Register::HighByte(index)) => {
                if !frame.isa().is_x86_family() || index >= 4 {
                    return Err(RecoveryError::Register);
                }
                Ok((frame.gpr[usize::from(index)] >> 8) & 255)
            }
            Value::Register(Register::Gpr(index)) => frame
                .gpr
                .get(usize::from(index))
                .copied()
                .ok_or(RecoveryError::Register),
        }
    }

    fn write(
        register: Register,
        value: u64,
        width: Width,
        frame: &mut Frame,
    ) -> Result<(), RecoveryError> {
        let value = value & width.mask();
        match register {
            Register::Zero => {}
            Register::Sp => frame.sp = value,
            Register::HighByte(index) => {
                if !frame.isa().is_x86_family() || index >= 4 || width != Width::Byte {
                    return Err(RecoveryError::Register);
                }
                let original = &mut frame.gpr[usize::from(index)];
                *original = (*original & !0xff00) | (value << 8);
            }
            Register::Gpr(index) => {
                let limit = match frame.isa() {
                    Isa::A64 => 31,
                    Isa::X64 => 16,
                    Isa::X86 => 8,
                };
                if usize::from(index) >= limit {
                    return Err(RecoveryError::Register);
                }
                let partial =
                    frame.isa().is_x86_family() && matches!(width, Width::Byte | Width::Half);
                let original = frame
                    .gpr
                    .get_mut(usize::from(index))
                    .ok_or(RecoveryError::Register)?;
                *original = if partial {
                    (*original & !width.mask()) | value
                } else {
                    value
                };
            }
        }
        Ok(())
    }
}

impl BinaryCompletion {
    pub fn tag(self) -> u64 {
        self.kind.flag_tag(self.width)
    }

    fn nzcv(self, left: u64, right: u64, result: u64) -> u64 {
        let bits = self.width.bits();
        let mask = self.width.mask();
        let (left, right) = (left & mask, right & mask);
        let sign = 1u64 << (bits - 1);
        let (carry, overflow) = match self.kind {
            Binary::Add => (
                u128::from(left) + u128::from(right) > u128::from(mask),
                (!(left ^ right) & (left ^ result) & sign) != 0,
            ),
            Binary::Sub => (
                left >= right,
                ((left ^ right) & (left ^ result) & sign) != 0,
            ),
            _ => (false, false),
        };
        (u64::from(result & sign != 0) << 31)
            | (u64::from(result == 0) << 30)
            | (u64::from(carry) << 29)
            | (u64::from(overflow) << 28)
    }
}

#[cfg(test)]
mod tests;
