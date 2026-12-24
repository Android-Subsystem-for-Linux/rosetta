//! x64 原子写完成后的冷恢复：完成与 PC 由同一个记录决定。
use super::*;

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum X64AtomicOutcome {
    /// CAS/SWP 或普通完整写入已无条件完成这条 guest 指令。
    Always,
    /// XADD 的 CAS 只有写回预读旧值时才提交，否则从原 PC 重试。
    Compare { actual: u8, expected: u8 },
    /// 扩宽 CASP 必须匹配整个128位容器，包含 guest 字段以外的邻接字节。
    ComparePair {
        actual_low: u8,
        actual_high: u8,
        expected_low: u8,
        expected_high: u8,
    },
    /// STLXR 的 status 为零才提交，否则从原 PC 重试。
    Store { status: u8 },
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum X64AtomicKind {
    Xadd {
        source: Register,
        old: u8,
    },
    Cmpxchg {
        old: u8,
    },
    Xchg {
        source: Register,
        old: u8,
    },
    Binary {
        kind: Binary,
        right: Value,
        old: u8,
    },
    Carry {
        kind: CarryBinaryKind,
        right: Value,
        old: u8,
    },
    Unary {
        kind: UnaryKind,
        old: u8,
    },
    BitTest {
        old: u8,
        offset: u8,
    },
    Cmpxchg8b {
        old: u8,
    },
    Cmpxchg16b {
        old_low: u8,
        old_high: u8,
    },
}

/// x64 原子写完成后的冷恢复。生成码可能尚未提交寄存器和 RFLAGS；
/// 重试分支也可能尚未执行，因此完成与 PC 必须由同一个记录决定。
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct X64AtomicCompletion {
    pub pc: u64,
    pub next_pc: u64,
    pub kind: X64AtomicKind,
    pub outcome: X64AtomicOutcome,
    pub width: Width,
}

impl X64AtomicCompletion {
    pub(super) fn recover(
        &self,
        native: &NativeState,
        result: &mut Frame,
    ) -> Result<(), RecoveryError> {
        if !result.isa().is_x86_family() {
            return Err(RecoveryError::Operation);
        }
        // 完成区间内 guest 寄存器尚未提交，原生寄存器加 Frame 中的记录即
        // 本指令开始时的状态；入口 Frame 只在本指令是片段首条时等于它。
        let original = result.clone();
        let read = |index: u8| {
            native
                .gpr
                .get(usize::from(index))
                .copied()
                .ok_or(RecoveryError::Register)
        };
        let committed = match self.outcome {
            X64AtomicOutcome::Always => true,
            X64AtomicOutcome::Compare { actual, expected } => {
                (read(actual)? ^ read(expected)?) & self.width.mask() == 0
            }
            X64AtomicOutcome::ComparePair {
                actual_low,
                actual_high,
                expected_low,
                expected_high,
            } => {
                read(actual_low)? == read(expected_low)?
                    && read(actual_high)? == read(expected_high)?
            }
            X64AtomicOutcome::Store { status } => read(status)? as u32 == 0,
        };
        if !committed {
            result.pc = self.pc;
            return Ok(());
        }
        match self.kind {
            X64AtomicKind::Xadd { source, old } => {
                let old = read(old)?;
                let input = Layout::read(Value::Register(source), &original)?;
                let value = old.wrapping_add(input) & self.width.mask();
                Layout::write(source, old, self.width, result)?;
                result.deferred = [old, input, value, Binary::Add.flag_tag(self.width)];
            }
            X64AtomicKind::BitTest { old, offset } => {
                let old = read(old)?;
                let offset = read(offset)?;
                let bits = u64::from(self.width.bits());
                if offset >= bits {
                    return Err(RecoveryError::Operation);
                }
                result.deferred = original.deferred;
                result.deferred[3] &= !0x2000;
                result.deferred[3] |= 0x1000 | (((old >> offset) & 1) << 13);
            }
            X64AtomicKind::Cmpxchg8b { old } => {
                let old = read(old)?;
                let expected = (original.gpr[0] & u64::from(u32::MAX))
                    | ((original.gpr[2] & u64::from(u32::MAX)) << 32);
                let matches = old == expected;
                if !matches {
                    result.gpr[0] = u64::from(old as u32);
                    result.gpr[2] = u64::from((old >> 32) as u32);
                }
                result.deferred = original.deferred;
                result.deferred[3] &= !0x8000;
                result.deferred[3] |= 0x4000 | (u64::from(matches) << 15);
            }
            X64AtomicKind::Cmpxchg16b { old_low, old_high } => {
                let old_low = read(old_low)?;
                let old_high = read(old_high)?;
                let matches = old_low == original.gpr[0] && old_high == original.gpr[2];
                if !matches {
                    result.gpr[0] = old_low;
                    result.gpr[2] = old_high;
                }
                result.deferred = original.deferred;
                result.deferred[3] &= !0x8000;
                result.deferred[3] |= 0x4000 | (u64::from(matches) << 15);
            }
            X64AtomicKind::Unary { kind, old } => {
                let old = read(old)?;
                let mask = self.width.mask();
                match kind {
                    UnaryKind::Not => result.deferred = original.deferred,
                    UnaryKind::Neg => {
                        let value = old.wrapping_neg() & mask;
                        result.deferred = [0, old, value, Binary::Sub.flag_tag(self.width)];
                    }
                    UnaryKind::Inc | UnaryKind::Dec => {
                        let old_carry = Self::carry(&original)?;
                        let binary = if kind == UnaryKind::Inc {
                            Binary::Add
                        } else {
                            Binary::Sub
                        };
                        let value = if kind == UnaryKind::Inc {
                            old.wrapping_add(1)
                        } else {
                            old.wrapping_sub(1)
                        } & mask;
                        result.deferred = [
                            old,
                            1,
                            value,
                            binary.flag_tag(self.width) | 0x20 | (old_carry << 6),
                        ];
                    }
                }
            }
            X64AtomicKind::Carry { kind, right, old } => {
                let old = read(old)?;
                let right = Layout::read(right, &original)?;
                let old_carry = Self::carry(&original)?;
                let mask = self.width.mask();
                let value = match kind {
                    CarryBinaryKind::Add => old.wrapping_add(right).wrapping_add(old_carry),
                    CarryBinaryKind::Subtract => old.wrapping_sub(right).wrapping_sub(old_carry),
                } & mask;
                result.deferred = [
                    old,
                    right,
                    value,
                    kind.flag_tag(self.width) | (old_carry << 6),
                ];
            }
            X64AtomicKind::Binary { kind, right, old } => {
                let old = read(old)?;
                let right = Layout::read(right, &original)?;
                let value = kind.evaluate(self.width, old, right);
                result.deferred = [old, right, value, kind.flag_tag(self.width)];
            }
            X64AtomicKind::Xchg { source, old } => {
                // XCHG 不建立新算术记录；后面的统一物化只表示同一组旧 RFLAGS。
                Layout::write(source, read(old)?, self.width, result)?;
                result.deferred = original.deferred;
            }
            X64AtomicKind::Cmpxchg { old } => {
                let old = read(old)?;
                let expected = original.gpr[0];
                let mask = self.width.mask();
                result.gpr[0] = if expected & mask == old & mask {
                    expected
                } else if matches!(self.width, Width::Byte | Width::Half) {
                    (expected & !mask) | (old & mask)
                } else {
                    old & mask
                };
                result.deferred = [
                    expected,
                    old,
                    expected.wrapping_sub(old) & mask,
                    Binary::Sub.flag_tag(self.width),
                ];
            }
        }
        result
            .materialize_flags()
            .map_err(|_| RecoveryError::Flags)?;
        result.pc = self.next_pc;
        Ok(())
    }

    fn carry(original: &Frame) -> Result<u64, RecoveryError> {
        let mut flags = original.clone();
        flags
            .materialize_flags()
            .map_err(|_| RecoveryError::Flags)?;
        Ok(flags.flags & 1)
    }
}
