//! 原生 PC 对应的架构位置与冷恢复；不读取宿主内存，不分配执行期缓存。
#![forbid(unsafe_code)]

use crate::{ir::*, source::Isa, state::Frame, target::Target};

#[derive(Clone, Debug, PartialEq, Eq)]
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Pc {
    Guest(u64),
    /// A64 call 的目标已捕获，LR 可以从下一条逻辑 PC 重建。
    Target,
    /// 冷出口的目标已发布；尚未提交的 syscall/ISB 必须重新到达原指令。
    Exit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Location {
    Hardware(u8),
    /// 原生 pre/post-index 已完成访存；scratch 中是更新后的映射地址。
    GuestAddress(u8),
    /// x64 部分寄存器 load 已完成，目的的高位仍在其原硬件寄存器。
    Low {
        hardware: u8,
        original: u8,
        width: Width,
    },
    Frame(Register),
    Constant(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Binding {
    pub register: Register,
    pub location: Location,
}

/// 纯整数操作没有 guest 访存或同步异常；在前导指令中恢复时可以完成
/// 该操作并停在下一条 guest 指令，而不保存即将被覆盖的旧延迟标志位。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BinaryCompletion {
    pub kind: Binary,
    pub destination: Option<Register>,
    pub left: Value,
    pub right: Value,
    pub width: Width,
    pub flags: Flags,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Layout {
    /// 未列出的寄存器按 ISA 的固定入口契约恢复，避免每点存 31 项。
    pub bindings: Vec<Binding>,
    pub complete_binary: Option<BinaryCompletion>,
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
}

impl Location {
    fn read(self, native: &NativeState, frame: &Frame) -> Result<u64, RecoveryError> {
        match self {
            Self::Hardware(index) => native
                .gpr
                .get(usize::from(index))
                .copied()
                .ok_or(RecoveryError::Register),
            Self::GuestAddress(index) => Ok(Self::Hardware(index)
                .read(native, frame)?
                .wrapping_sub(frame.window_base)),
            Self::Low {
                hardware,
                original,
                width,
            } => {
                if frame.isa() != Isa::X64
                    || original >= 16
                    || !matches!(width, Width::Byte | Width::Half)
                {
                    return Err(RecoveryError::Operation);
                }
                let high = native.gpr[usize::from(original)];
                let low = Self::Hardware(hardware).read(native, frame)?;
                let mask = (1u64 << width.bits()) - 1;
                Ok((high & !mask) | (low & mask))
            }
            Self::Frame(register) => Layout::read(Value::Register(register), frame),
            Self::Constant(value) => Ok(value),
        }
    }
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
        if saved.isa() == Isa::A64 {
            // DIT 可能已由前面的 guest 指令改变；先接收当前托管现场，
            // 后面的软件整数完成只能覆盖 NZCV，不能恢复成入口旧 DIT。
            result.merge_a64_pstate(native.flags, target.a64_pstate_mask());
        }
        let registers = if saved.isa() == Isa::A64 { 31 } else { 16 };
        for index in 0..registers {
            if !matches!(index, 16 | 17 | 18 | 27 | 28) {
                result.gpr[index] = native.gpr[index];
            }
        }
        result.q = native.q;
        result.fpcr = native.fpcr;
        result.fpsr = native.fpsr;
        for binding in &self.bindings {
            let value = binding.location.read(native, saved)?;
            Self::write(binding.register, value, Width::Double, &mut result)?;
        }
        if let Some(operation) = self.complete_binary {
            if !matches!(operation.width, Width::Word | Width::Double)
                || (operation.flags == Flags::A64 && saved.isa() != Isa::A64)
                || (operation.flags == Flags::X64 && saved.isa() != Isa::X64)
            {
                return Err(RecoveryError::Operation);
            }
            // 输入 GPR 尚未被 guest 结果覆盖；不依赖正在改写的 x19–x22。
            let left = Self::read(operation.left, &result)?;
            let right = Self::read(operation.right, &result)?;
            let value = operation.evaluate(left, right);
            if let Some(destination) = operation.destination {
                Self::write(destination, value, operation.width, &mut result)?;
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
        } else if saved.isa() == Isa::X64 {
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
        result.pc = match pc {
            Pc::Guest(pc) => pc,
            Pc::Target => saved.pc,
            Pc::Exit => {
                ExitKind::recover_pc(saved.exit, saved.pc).map_err(|_| RecoveryError::Exit)?
            }
        };
        Ok(result)
    }

    fn read(value: Value, frame: &Frame) -> Result<u64, RecoveryError> {
        match value {
            Value::Immediate(value) => Ok(value),
            Value::Register(Register::Zero) => Ok(0),
            Value::Register(Register::Sp) => Ok(frame.sp),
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
        let value = if width == Width::Word {
            u64::from(value as u32)
        } else {
            value
        };
        match register {
            Register::Zero => {}
            Register::Sp => frame.sp = value,
            Register::Gpr(index) => {
                *frame
                    .gpr
                    .get_mut(usize::from(index))
                    .ok_or(RecoveryError::Register)? = value
            }
        }
        Ok(())
    }
}

impl BinaryCompletion {
    pub fn evaluate(self, left: u64, right: u64) -> u64 {
        let result = match self.kind {
            Binary::Add => left.wrapping_add(right),
            Binary::Sub => left.wrapping_sub(right),
            Binary::And => left & right,
            Binary::Or => left | right,
            Binary::Xor => left ^ right,
        };
        if self.width == Width::Word {
            u64::from(result as u32)
        } else {
            result
        }
    }

    pub fn tag(self) -> u64 {
        (self.kind as u64 + 1) | if self.width == Width::Double { 8 } else { 0 }
    }

    fn nzcv(self, left: u64, right: u64, result: u64) -> u64 {
        let bits = self.width.bits();
        let mask = if bits == 64 {
            u64::MAX
        } else {
            u64::from(u32::MAX)
        };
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
