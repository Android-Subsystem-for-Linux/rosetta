//! A64 托管位合并与 x64 唯一延迟记录的冷边界物化。
use super::Frame;

impl Frame {
    /// 发射器在零计数时保留旧记录；外部构造的同义记录在入场时折叠，
    /// 使条件查询只面对实际更新过 flags 的移位记录。补丁仍由唯一物化规则处理。
    #[cfg_attr(
        not(all(
            target_arch = "aarch64",
            any(target_os = "android", target_os = "linux")
        )),
        expect(
            dead_code,
            reason = "仅原生 A64 Linux/Android 入场消费记录规范化，其他目标只离线编译"
        )
    )]
    pub(crate) fn resolve_noop_flags(&mut self) -> Result<(), InvalidFlags> {
        let tag = self.deferred[3] & 0xfff;
        let mask = if tag & 7 == 6 {
            if tag & 0x18 == 0x18 { 63 } else { 31 }
        } else if tag & 0x800 != 0 {
            63
        } else {
            return Ok(());
        };
        if self.deferred[1] & mask == 0 {
            self.materialize_flags()?;
        }
        Ok(())
    }

    /// 软件整数完成只合并计算出的 NZCV，保留已恢复的 DIT 和其他 guest 状态。
    pub(crate) fn merge_nzcv(&mut self, value: u64) {
        self.merge_a64_pstate(value, Self::NZCV_MASK);
    }

    /// mask 取自 Target 的托管条件；软件整数完成只用 merge_nzcv。
    pub(crate) fn merge_a64_pstate(&mut self, value: u64, mask: u64) {
        self.flags = (self.flags & !mask) | (value & mask);
    }

    /// x64 延迟标志物化到 RFLAGS；tag 为零表示已物化，物化后统一清零。
    /// A64 帧的 `flags` 是 PSTATE，没有延迟标志（bridge 直接调用在原生代码内切入 A64 时
    /// 不清空 `Frame.deferred`，离场后由这里统一丢弃）。
    pub fn materialize_flags(&mut self) -> Result<(), InvalidFlags> {
        if self.isa() != crate::source::Isa::X64 {
            self.deferred = [0; 4];
            return Ok(());
        }
        let [left, right, result, tag] = self.deferred;
        if tag == 0 {
            self.deferred = [0; 4];
            return Ok(());
        }
        if tag & 0xf000 != 0 {
            if tag >> 16 != 0 {
                return Err(InvalidFlags { tag });
            }
            let patches = tag & 0xf000;
            // 先求入口记录的完整 RFLAGS，再应用 CF/ZF 补丁。
            self.deferred = [left, right, result, tag & 0xfff];
            self.materialize_flags()?;
            if patches & 0x1000 != 0 {
                self.flags = (self.flags & !1) | ((tag >> 13) & 1);
            }
            if patches & 0x4000 != 0 {
                self.flags = (self.flags & !0x40) | (((tag >> 15) & 1) << 6);
            }
            self.deferred = [0; 4];
            return Ok(());
        }
        if tag & 7 == 6 {
            let direction = (tag >> 5) & 3;
            if tag >> 7 != 0 || direction == 3 {
                return Err(InvalidFlags { tag });
            }
            let bits = 8u32 << ((tag >> 3) & 3);
            let mask = u64::MAX >> (64 - bits);
            let count_mask = if bits == 64 { 63 } else { 31 };
            let count = (right & count_mask) as u32;
            if count == 0 {
                self.deferred = [0; 4];
                return Ok(());
            }
            let sign = 1u64 << (bits - 1);
            let (a, r) = (left & mask, result & mask);
            let carry = match direction {
                0 if count <= bits => (a >> (bits - count)) & 1 != 0,
                1 if count <= bits => (a >> (count - 1)) & 1 != 0,
                2 if count < bits => (a >> (count - 1)) & 1 != 0,
                2 => a & sign != 0,
                _ => false,
            };
            let overflow = if count != 1 {
                false
            } else {
                match direction {
                    0 => (r & sign != 0) ^ carry,
                    1 => a & sign != 0,
                    _ => false,
                }
            };
            let flags = u64::from(carry)
                | (u64::from((r as u8).count_ones().is_multiple_of(2)) << 2)
                | (u64::from(r == 0) << 6)
                | (u64::from(r & sign != 0) << 7)
                | (u64::from(overflow) << 11);
            self.flags = (self.flags & !0x8d5) | flags;
            self.deferred = [0; 4];
            return Ok(());
        }
        if tag & 7 == 7 {
            if tag >> 6 != 0 {
                return Err(InvalidFlags { tag });
            }
            let bits = 8u32 << ((tag >> 3) & 3);
            let mask = u64::MAX >> (64 - bits);
            let sign = 1u64 << (bits - 1);
            let (high, low) = (left, result & mask);
            let overflow = if tag & 0x20 != 0 {
                high != if low & sign != 0 { u64::MAX } else { 0 }
            } else {
                high != 0
            };
            // x86 未定义的 PF/ZF/SF 选择由低半积确定，AF 取零。
            let flags = u64::from(overflow)
                | (u64::from((low as u8).count_ones().is_multiple_of(2)) << 2)
                | (u64::from(low == 0) << 6)
                | (u64::from(low & sign != 0) << 7)
                | (u64::from(overflow) << 11);
            self.flags = (self.flags & !0x8d5) | flags;
            self.deferred = [0; 4];
            return Ok(());
        }
        if tag & 0x800 != 0 {
            if tag & !0x838 != 0 || tag & 0x18 == 0 {
                return Err(InvalidFlags { tag });
            }
            let direction_right = tag & 0x20 != 0;
            let bits = 8u32 << ((tag >> 3) & 3);
            let mask = u64::MAX >> (64 - bits);
            let count = (right & 0x3f).min(u64::from(bits)) as u32;
            if count == 0 {
                self.deferred = [0; 4];
                return Ok(());
            }
            let (a, r) = (left & mask, result & mask);
            let carry = if direction_right {
                (a >> (count - 1)) & 1 != 0
            } else {
                (a >> (bits - count)) & 1 != 0
            };
            let sign = 1u64 << (bits - 1);
            let overflow = count == 1 && (a ^ r) & sign != 0;
            let flags = u64::from(carry)
                | (u64::from((r as u8).count_ones().is_multiple_of(2)) << 2)
                | (u64::from(r == 0) << 6)
                | (u64::from(r & sign != 0) << 7)
                | (u64::from(overflow) << 11);
            self.flags = (self.flags & !0x8d5) | flags;
            self.deferred = [0; 4];
            return Ok(());
        }
        if tag & 0x400 != 0 {
            if tag & !0x478 != 0 {
                return Err(InvalidFlags { tag });
            }
            let subtract = tag & 0x20 != 0;
            let old_carry = (tag >> 6) & 1;
            let bits = 8u32 << ((tag >> 3) & 3);
            let mask = u64::MAX >> (64 - bits);
            let sign = 1u64 << (bits - 1);
            let (a, b, r) = (left & mask, right & mask, result & mask);
            let (carry, overflow) = if subtract {
                (
                    u128::from(a) < u128::from(b) + u128::from(old_carry),
                    ((a ^ b) & (a ^ r) & sign) != 0,
                )
            } else {
                (
                    u128::from(a) + u128::from(b) + u128::from(old_carry) > u128::from(mask),
                    (!(a ^ b) & (a ^ r) & sign) != 0,
                )
            };
            let flags = u64::from(carry)
                | (u64::from((r as u8).count_ones().is_multiple_of(2)) << 2)
                | (u64::from((a ^ b ^ r) & 16 != 0) << 4)
                | (u64::from(r == 0) << 6)
                | (u64::from(r & sign != 0) << 7)
                | (u64::from(overflow) << 11);
            self.flags = (self.flags & !0x8d5) | flags;
            self.deferred = [0; 4];
            return Ok(());
        }
        if tag & 0x200 != 0 {
            // 旋转记录的 x20：有效计数、原始计数为一位，以及旧 PF/AF/ZF/SF/CF。
            if tag & !0x278 != 0 {
                return Err(InvalidFlags { tag });
            }
            let kind = (tag >> 5) & 3;
            let bits = 8u32 << ((tag >> 3) & 3);
            let mask = u64::MAX >> (64 - bits);
            let count = (right & 0x3f) as u32;
            let old = (right >> 8) & 0xd5;
            let (a, r) = (left & mask, result & mask);
            let carry = match kind {
                0 => r & 1 != 0,
                1 => r & (1u64 << (bits - 1)) != 0,
                2 if count > 0 && count <= bits => (a >> (bits - count)) & 1 != 0,
                3 if count > 0 && count <= bits => (a >> (count - 1)) & 1 != 0,
                _ => old & 1 != 0,
            };
            let overflow = if right & 0x40 == 0 {
                false
            } else {
                match kind {
                    0 | 2 => (r & (1u64 << (bits - 1)) != 0) ^ carry,
                    _ => ((r >> (bits - 1)) ^ (r >> (bits - 2))) & 1 != 0,
                }
            };
            let flags = (old & 0xd4) | u64::from(carry) | (u64::from(overflow) << 11);
            self.flags = (self.flags & !0x8d5) | flags;
            self.deferred = [0; 4];
            return Ok(());
        }
        if tag & 0x100 != 0 {
            let kind = (tag >> 5) & 7;
            if tag >> 9 != 0
                || tag & 7 != 0
                || tag & 0x1f == 0
                || kind > 7
                || kind >= 5 && tag & 0x18 == 0x08
            {
                return Err(InvalidFlags { tag });
            }
            let bits = 8u32 << ((tag >> 3) & 3);
            let mask = u64::MAX >> (64 - bits);
            let source = left & mask;
            let result = result & mask;
            let (carry, zero, sign, parity) = match kind {
                0 => (false, source == 0, false, false),
                1 | 2 => (
                    source == 0,
                    result == 0,
                    result & (1u64 << (bits - 1)) != 0,
                    (result as u8).count_ones().is_multiple_of(2),
                ),
                3 | 4 => (
                    false,
                    source == 0,
                    result & (1u64 << (bits - 1)) != 0,
                    (result as u8).count_ones().is_multiple_of(2),
                ),
                5 => (
                    false,
                    result == 0,
                    result & (1u64 << (bits - 1)) != 0,
                    (result as u8).count_ones().is_multiple_of(2),
                ),
                6 => (
                    source != 0,
                    result == 0,
                    result & (1u64 << (bits - 1)) != 0,
                    (result as u8).count_ones().is_multiple_of(2),
                ),
                7 => (
                    source == 0,
                    result == 0,
                    result & (1u64 << (bits - 1)) != 0,
                    (result as u8).count_ones().is_multiple_of(2),
                ),
                _ => unreachable!("validated bit count tag"),
            };
            let flags = u64::from(carry)
                | (u64::from(parity) << 2)
                | (u64::from(zero) << 6)
                | (u64::from(sign) << 7);
            self.flags = (self.flags & !0x8d5) | flags;
            self.deferred = [0; 4];
            return Ok(());
        }
        let preserve_carry = tag & 0x20 != 0;
        if tag >> 7 != 0
            || !matches!(tag & 7, 1..=5)
            || preserve_carry && !matches!(tag & 7, 1 | 2)
            || !preserve_carry && tag & 0x40 != 0
        {
            return Err(InvalidFlags { tag });
        }
        let bits = 8u32 << ((tag >> 3) & 3);
        let mask = u64::MAX >> (64 - bits);
        let sign = 1u64 << (bits - 1);
        let (a, b, r) = (left & mask, right & mask, result & mask);
        let (carry, overflow, auxiliary) = match tag & 7 {
            1 => (
                (u128::from(a) + u128::from(b)) > u128::from(mask),
                (!(a ^ b) & (a ^ r) & sign) != 0,
                (a ^ b ^ r) & 16 != 0,
            ),
            2 => (
                a < b,
                ((a ^ b) & (a ^ r) & sign) != 0,
                (a ^ b ^ r) & 16 != 0,
            ),
            3..=5 => (false, false, false),
            _ => unreachable!("validated deferred flag tag"),
        };
        let carry = if preserve_carry {
            tag & 0x40 != 0
        } else {
            carry
        };
        let flags = u64::from(carry)
            | (u64::from((r as u8).count_ones().is_multiple_of(2)) << 2)
            | (u64::from(auxiliary) << 4)
            | (u64::from(r == 0) << 6)
            | (u64::from(r & sign != 0) << 7)
            | (u64::from(overflow) << 11);
        self.flags = (self.flags & !0x8d5) | flags;
        self.deferred = [0; 4];
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("非法的延迟标志位类型: {tag:#x}")]
pub struct InvalidFlags {
    tag: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Isa;

    #[test]
    fn materialize_flags_discards_stale_deferred_record_on_a64_frame() {
        let mut frame = Frame::new(Isa::A64);
        frame.flags = 0x6000_0000;
        frame.deferred = [0, 0, 0, 5 | (2 << 3)];
        frame.materialize_flags().unwrap();
        assert_eq!(frame.flags, 0x6000_0000);
        assert_eq!(frame.deferred, [0; 4]);
    }
}
