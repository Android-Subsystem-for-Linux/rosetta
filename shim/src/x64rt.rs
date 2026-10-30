//! x64rt 的 x64emu_t 现场与 shim Frame 的双向转换。
//! 本文件的转换不调用 unsafe；生成绑定中的 C union 方法只作布局定义，不被调用。

include!(concat!(env!("CARGO_MANIFEST_DIR"), "/abi/x64rt.rs"));

/// bindgen 从 x64rt 的实际 C 编译命令生成的布局；转换只读写字节，不展开 C union。
pub mod layout {
    #![allow(
        unsafe_code,
        clippy::all,
        non_camel_case_types,
        non_snake_case,
        non_upper_case_globals
    )]
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/abi/x64emu.rs"));
}

use crate::{
    source::Isa,
    state::{Frame, X64rtResume},
};
use core::mem::{offset_of, size_of};
use layout::x64emu_s;

/// 只传输 shim 使用的架构状态；Box64 的 context、线程与信号字段保持原样。
pub const X64EMU_STATE_SIZE: usize = offset_of!(x64emu_s, segs_offs) + size_of::<[usize; 6]>();

impl Frame {
    pub fn enter_x64emu(&mut self, bytes: &[u8], pointer: u64) {
        assert_eq!(bytes.len(), X64EMU_STATE_SIZE, "x64emu state size");
        let resume = X64rtResume {
            pc: self.pc,
            sp: self.sp,
            flags: self.flags,
            tls: self.tls,
            fpcr: self.fpcr,
            fpsr: self.fpsr,
        };
        let window_base = self.window_base;
        let mut frame = Self::new(Isa::X64);
        frame.window_base = window_base;
        frame.x64rt = pointer;
        frame.x64rt_resume = resume;
        for index in 0..16 {
            frame.gpr[index] = Self::u64_at(bytes, offset_of!(x64emu_s, regs) + index * 8);
        }
        frame.pc = Self::u64_at(bytes, offset_of!(x64emu_s, ip));
        frame.flags = Self::u64_at(bytes, offset_of!(x64emu_s, eflags));
        frame.tls[0] = self.tls[0];
        frame.tls[1] = self.tls[1];
        frame.tls[2] = Self::u64_at(bytes, offset_of!(x64emu_s, segs_offs) + 4 * 8);
        frame.tls[3] = Self::u64_at(bytes, offset_of!(x64emu_s, segs_offs) + 5 * 8);
        for index in 0..16 {
            frame.q[index] = Self::bytes_at::<16>(bytes, offset_of!(x64emu_s, xmm) + index * 16);
            frame.q[16 + index] =
                Self::bytes_at::<16>(bytes, offset_of!(x64emu_s, ymm) + index * 16);
        }
        let top = (Self::u32_at(bytes, offset_of!(x64emu_s, top)) & 7) as usize;
        let tags = Self::u64_at(bytes, offset_of!(x64emu_s, fpu_tags)) as u16;
        let stack = if tags == 0xffff { 0 } else { 8 - top };
        let cw = Self::u32_at(bytes, offset_of!(x64emu_s, cw)) as u64;
        let sw =
            (Self::u32_at(bytes, offset_of!(x64emu_s, sw)) as u64 & !0x3800) | ((top as u64) << 11);
        frame.x87_status = (cw & 0xffff) | (sw << 16) | ((tags as u64) << 32);
        frame.mxcsr = u64::from(Self::u32_at(bytes, offset_of!(x64emu_s, mxcsr)));
        frame.fpcr = Self::fpcr_from_mxcsr(frame.mxcsr);
        for index in 0..8 {
            if index < stack {
                let physical = (top + index) & 7;
                let value = Self::u64_at(bytes, offset_of!(x64emu_s, x87) + physical * 8);
                let cached = Self::u64_at(
                    bytes,
                    offset_of!(x64emu_s, fpu_ld) + physical * size_of::<layout::fpu_ld_t>() + 10,
                );
                let raw = if cached != 0 && cached == value {
                    Self::bytes_at::<10>(
                        bytes,
                        offset_of!(x64emu_s, fpu_ld) + physical * size_of::<layout::fpu_ld_t>(),
                    )
                } else {
                    Self::f64_to_x87(value)
                };
                frame.x87[index][..10].copy_from_slice(&raw);
            } else {
                let value = Self::u64_at(bytes, offset_of!(x64emu_s, mmx) + index * 8);
                frame.x87[index][..8].copy_from_slice(&value.to_le_bytes());
            }
        }
        *self = frame;
    }

    pub fn export_x64emu(&self, bytes: &mut [u8]) {
        assert_eq!(bytes.len(), X64EMU_STATE_SIZE, "x64emu state size");
        for index in 0..16 {
            Self::put_u64(
                bytes,
                offset_of!(x64emu_s, regs) + index * 8,
                self.gpr[index],
            );
        }
        Self::put_u64(bytes, offset_of!(x64emu_s, ip), self.pc);
        Self::put_u64(bytes, offset_of!(x64emu_s, eflags), self.flags);
        Self::put_u64(bytes, offset_of!(x64emu_s, old_ip), self.pc);
        for index in 0..16 {
            Self::put_bytes(
                bytes,
                offset_of!(x64emu_s, xmm) + index * 16,
                &self.q[index],
            );
            Self::put_bytes(
                bytes,
                offset_of!(x64emu_s, ymm) + index * 16,
                &self.q[16 + index],
            );
        }
        let top = ((self.x87_status >> 27) & 7) as usize;
        let tags = ((self.x87_status >> 32) & 0xffff) as u16;
        let stack = if tags == 0xffff { 0 } else { 8 - top };
        Self::put_u32(bytes, offset_of!(x64emu_s, top), top as u32);
        Self::put_u32(
            bytes,
            offset_of!(x64emu_s, fpu_stack),
            (0..8)
                .filter(|index| (tags >> (index * 2)) & 3 != 3)
                .count() as u32,
        );
        Self::put_u32(
            bytes,
            offset_of!(x64emu_s, cw),
            (self.x87_status & 0xffff) as u32,
        );
        Self::put_u32(
            bytes,
            offset_of!(x64emu_s, sw),
            ((self.x87_status >> 16) & 0xffff) as u32,
        );
        Self::put_u64(bytes, offset_of!(x64emu_s, fpu_tags), u64::from(tags));
        Self::put_u32(bytes, offset_of!(x64emu_s, mxcsr), self.mxcsr as u32);
        for index in 0..8 {
            if index < stack {
                let physical = (top + index) & 7;
                let raw: [u8; 10] = self.x87[index][..10].try_into().expect("x87 slot");
                let value = Self::x87_to_f64(raw);
                Self::put_u64(bytes, offset_of!(x64emu_s, x87) + physical * 8, value);
                let offset =
                    offset_of!(x64emu_s, fpu_ld) + physical * size_of::<layout::fpu_ld_t>();
                Self::put_bytes(bytes, offset, &raw);
                Self::put_u64(bytes, offset + 10, value);
            } else {
                let value = u64::from_le_bytes(self.x87[index][..8].try_into().expect("mmx slot"));
                Self::put_u64(bytes, offset_of!(x64emu_s, mmx) + index * 8, value);
                let offset = offset_of!(x64emu_s, fpu_ld) + index * size_of::<layout::fpu_ld_t>();
                Self::put_u64(bytes, offset + 10, 0);
            }
        }
        Self::put_u32(bytes, offset_of!(x64emu_s, df), 0);
        for field in [
            offset_of!(x64emu_s, op1),
            offset_of!(x64emu_s, op2),
            offset_of!(x64emu_s, res),
        ] {
            Self::put_u64(bytes, field, 0);
        }
        Self::put_u64(bytes, offset_of!(x64emu_s, segs_offs) + 4 * 8, self.tls[2]);
        Self::put_u64(bytes, offset_of!(x64emu_s, segs_offs) + 5 * 8, self.tls[3]);
    }

    pub fn resume_x64rt(&mut self, event: X64rtEvent) {
        let resume = self.x64rt_resume.clone();
        let window_base = self.window_base;
        let mut frame = Self::new(Isa::A64);
        frame.window_base = window_base;
        frame.pc = resume.pc;
        frame.sp = resume.sp;
        frame.flags = resume.flags;
        frame.tls = resume.tls;
        frame.fpcr = resume.fpcr;
        frame.fpsr = resume.fpsr;
        frame.gpr[0] = event.exit as u64;
        frame.gpr[1] = event.detail;
        *self = frame;
    }

    fn fpcr_from_mxcsr(mxcsr: u64) -> u64 {
        let rounding = [0_u64, 2, 1, 3][((mxcsr >> 13) & 3) as usize];
        (rounding << 22) | ((mxcsr >> 15 & 1) << 24)
    }

    fn f64_to_x87(bits: u64) -> [u8; 10] {
        let sign = ((bits >> 63) as u16) << 15;
        let exponent = ((bits >> 52) & 0x7ff) as i32;
        let fraction = bits & 0x000f_ffff_ffff_ffff;
        let (exp, mantissa) = if exponent == 0x7ff {
            (0x7fff, 0x8000_0000_0000_0000 | (fraction << 11))
        } else if exponent == 0 {
            if fraction == 0 {
                (0, 0)
            } else {
                let highest = 63 - fraction.leading_zeros() as i32;
                ((highest - 1074 + 16383) as u16, fraction << (63 - highest))
            }
        } else {
            (
                (exponent - 1023 + 16383) as u16,
                0x8000_0000_0000_0000 | (fraction << 11),
            )
        };
        let mut result = [0; 10];
        result[..8].copy_from_slice(&mantissa.to_le_bytes());
        result[8..].copy_from_slice(&(sign | exp).to_le_bytes());
        result
    }

    fn x87_to_f64(raw: [u8; 10]) -> u64 {
        let mantissa = u64::from_le_bytes(raw[..8].try_into().expect("x87 mantissa"));
        let exponent = u16::from_le_bytes(raw[8..].try_into().expect("x87 exponent"));
        let sign = u64::from(exponent & 0x8000) << 48;
        let exp = i32::from(exponent & 0x7fff);
        if exp == 0x7fff {
            let payload = (mantissa & 0x7fff_ffff_ffff_ffff) >> 11;
            return sign | 0x7ff0_0000_0000_0000 | if payload == 0 { 0 } else { payload.max(1) };
        }
        if exp == 0 || mantissa == 0 {
            return sign;
        }
        let unbiased = exp - 16383;
        if unbiased > 1023 {
            return sign | 0x7ff0_0000_0000_0000;
        }
        if unbiased < -1074 {
            return sign;
        }
        let value = (mantissa as f64) * 2_f64.powi(unbiased - 63);
        sign | value.to_bits()
    }

    fn u32_at(bytes: &[u8], offset: usize) -> u32 {
        u32::from_le_bytes(bytes[offset..offset + 4].try_into().expect("u32"))
    }

    fn u64_at(bytes: &[u8], offset: usize) -> u64 {
        u64::from_le_bytes(bytes[offset..offset + 8].try_into().expect("u64"))
    }

    fn bytes_at<const N: usize>(bytes: &[u8], offset: usize) -> [u8; N] {
        bytes[offset..offset + N]
            .try_into()
            .expect("fixed byte field")
    }

    fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn put_u64(bytes: &mut [u8], offset: usize, value: u64) {
        bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn put_bytes(bytes: &mut [u8], offset: usize, value: &[u8]) {
        bytes[offset..offset + value.len()].copy_from_slice(value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupt_exit_keeps_vector_and_instruction_length() {
        let kind = crate::ir::ExitKind::X64Interrupt {
            vector: 0x80,
            length: 2,
        };
        let (decoded, length) = crate::ir::ExitKind::decode(kind.encode(2)).unwrap();
        assert_eq!(decoded, kind);
        assert_eq!(length, 2);
    }

    #[test]
    fn x64emu_roundtrip_preserves_registers_vectors_and_gate_resume() {
        let mut bytes = vec![0; X64EMU_STATE_SIZE];
        for index in 0..16 {
            Frame::put_u64(
                &mut bytes,
                offset_of!(x64emu_s, regs) + index * 8,
                index as u64 + 1,
            );
            bytes[offset_of!(x64emu_s, xmm) + index * 16..][..16].fill(index as u8);
            bytes[offset_of!(x64emu_s, ymm) + index * 16..][..16].fill((index + 16) as u8);
        }
        Frame::put_u64(&mut bytes, offset_of!(x64emu_s, ip), 0x1234);
        Frame::put_u64(&mut bytes, offset_of!(x64emu_s, eflags), 0x202);
        Frame::put_u64(&mut bytes, offset_of!(x64emu_s, segs_offs) + 32, 0x5555);
        Frame::put_u64(&mut bytes, offset_of!(x64emu_s, segs_offs) + 40, 0x6666);
        Frame::put_u32(&mut bytes, offset_of!(x64emu_s, top), 0);
        Frame::put_u64(&mut bytes, offset_of!(x64emu_s, fpu_tags), 0xffff);
        let mut frame = Frame::new(Isa::A64);
        frame.pc = 0x9000;
        frame.sp = 0x8000;
        frame.flags = 0x4000;
        frame.tls = [1, 2, 3, 4];
        frame.enter_x64emu(&bytes, 0x7777);
        assert_eq!(frame.pc, 0x1234);
        assert_eq!(frame.gpr[15], 16);
        assert_eq!(frame.tls, [1, 2, 0x5555, 0x6666]);
        assert_eq!(frame.x64rt_resume.pc, 0x9000);
        frame.export_x64emu(&mut bytes);
        assert_eq!(Frame::u64_at(&bytes, offset_of!(x64emu_s, ip)), 0x1234);
        frame.resume_x64rt(X64rtEvent {
            exit: X64rtExit::Syscall,
            detail: 9,
        });
        assert_eq!(frame.isa(), Isa::A64);
        assert_eq!(frame.pc, 0x9000);
        assert_eq!(frame.sp, 0x8000);
        assert_eq!(frame.tls, [1, 2, 3, 4]);
        assert_eq!(frame.gpr[..2], [X64rtExit::Syscall as u64, 9]);
    }

    #[test]
    fn x87_double_conversion_keeps_special_values_and_sign() {
        for value in [0.0_f64, -0.0, 1.0, -2.5, f64::INFINITY] {
            let raw = Frame::f64_to_x87(value.to_bits());
            let converted = f64::from_bits(Frame::x87_to_f64(raw));
            assert_eq!(converted.to_bits(), value.to_bits(), "{value:?}");
        }
        assert_ne!(
            Frame::x87_to_f64(Frame::f64_to_x87(f64::NAN.to_bits())) & 0x7ff0_0000_0000_0000,
            0
        );
    }
}
