//! xta64 的 x64emu_t 现场与 shim Frame 的双向转换。
//! 本文件的转换不调用 unsafe；生成绑定中的 C union 方法只作布局定义，不被调用。

include!(concat!(env!("CARGO_MANIFEST_DIR"), "/abi/xta64.rs"));

/// bindgen 从 xta64 的实际 C 编译命令生成的布局；转换只读写字节，不展开 C union。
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
    state::{Frame, Xta64Resume},
    target::{Target, X64FastRound},
};
use core::mem::{offset_of, size_of};
use layout::x64emu_s;

/// 只传输 shim 使用的架构状态；Box64 的 context、线程与信号字段保持原样。
pub const X64EMU_STATE_SIZE: usize = offset_of!(x64emu_s, segs_offs) + size_of::<[usize; 6]>();

/// bridge 直接调用期间保存在 A64 栈上、调用返回时恢复的 x64 现场。runtime 的
/// `shim_bridge_call`/`shim_bridge_return` 与 [`Frame::finish_x64_bridge`] 共用此布局。
#[repr(C, align(16))]
#[derive(zerocopy::FromBytes, zerocopy::IntoBytes, zerocopy::KnownLayout, zerocopy::Immutable)]
pub struct X64BridgeRecord {
    /// bridge 中 RET（C3）的地址：返回后由这条 RET 弹出 x64 返回地址。
    pub rip: u64,
    pub flags: u64,
    pub fpcr: u64,
    pub fpsr: u64,
    /// FS/GS 基址（Frame.tls[2..4]）；A64 执行期间的 Sentry 往返只保留 A64 架构现场。
    pub segments: [u64; 2],
    /// SysV x86-64 被调用方保存的 GPR，次序见 [`Self::CALLEE_SAVED`]；末项不用。调用方
    /// 保存的 GPR 与 Box64 `call_n` 一样取 A64 函数返回时的值。
    pub gpr: [u64; 8],
    /// Frame 的 [`Frame::X64_SESSION`] 字节；只在会话离开 Frame 后（runtime 的 `Gate::park`）有效。
    pub session: [u8; (Frame::X64_SESSION_END - Frame::X64_SESSION) as usize],
}

impl X64BridgeRecord {
    pub const RIP: usize = offset_of!(Self, rip);
    pub const FLAGS: usize = offset_of!(Self, flags);
    pub const FPCR: usize = offset_of!(Self, fpcr);
    pub const FPSR: usize = offset_of!(Self, fpsr);
    pub const SEGMENTS: usize = offset_of!(Self, segments);
    pub const GPR: usize = offset_of!(Self, gpr);
    pub const SESSION: usize = offset_of!(Self, session);
    pub const SIZE: usize = size_of::<Self>();
    /// RBX、RSP、RBP、R12–R15。
    pub const CALLEE_SAVED: [usize; 7] = [3, 4, 5, 12, 13, 14, 15];
}

impl Xta64Options {
    /// Box64 的默认值：`BOX64_DYNAREC_FASTNAN=1`、`BOX64_DYNAREC_FASTROUND=1`。
    pub const BOX64_DEFAULT: Self = Self {
        fast_nan: 1,
        fast_round: 1,
    };

    /// gate 进入时的 x2；超出 Box64 取值范围的值报错。
    pub fn from_register(value: u64) -> Result<Self, String> {
        let options = Self {
            fast_nan: value as u8,
            fast_round: (value >> 8) as u8,
        };
        if options.fast_nan > 1 || options.fast_round > 2 {
            return Err(format!(
                "xta64 options out of Box64 range: x2={value:#x} fast_nan={} fast_round={}",
                options.fast_nan, options.fast_round
            ));
        }
        Ok(options)
    }

    pub const fn to_register(self) -> u64 {
        self.fast_nan as u64 | (self.fast_round as u64) << 8
    }

    /// x64 产物的编译条件：`base` 加上这两个选项。
    pub fn target(self, base: Target) -> Target {
        base.with_x64_fast_nan(self.fast_nan != 0)
            .with_x64_fast_round(match self.fast_round {
                0 => X64FastRound::Precise,
                1 => X64FastRound::Native,
                _ => X64FastRound::IntegerToFloat,
            })
    }
}

impl Frame {
    pub fn enter_x64emu(&mut self, bytes: &[u8], pointer: u64) {
        assert_eq!(bytes.len(), X64EMU_STATE_SIZE, "x64emu state size");
        let resume = Xta64Resume {
            pc: self.pc,
            sp: self.sp,
            flags: self.flags,
            tls: self.tls,
            fpcr: self.fpcr,
            fpsr: self.fpsr,
        };
        let tpidr = [self.tls[0], self.tls[1]];
        self.reset(Isa::X64);
        let frame = self;
        frame.xta64 = pointer;
        frame.xta64_resume = resume;
        for index in 0..16 {
            frame.gpr[index] = Self::u64_at(bytes, offset_of!(x64emu_s, regs) + index * 8);
        }
        frame.pc = Self::u64_at(bytes, offset_of!(x64emu_s, ip));
        frame.flags = Self::u64_at(bytes, offset_of!(x64emu_s, eflags));
        frame.tls[0] = tpidr[0];
        frame.tls[1] = tpidr[1];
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

    /// bridge 直接调用从 A64 返回：x0/x1 是 RAX/RDX（与 Box64 `call_n` 相同），被调用方
    /// 保存的 GPR 取自记录，其余 GPR 与全部向量寄存器保持 A64 返回时的值（SysV 中它们
    /// 都由调用方保存）；A64 x19–x22 按 AAPCS64 保持了
    /// x64 的延迟标志记录。x64 会话仍在 Frame 中时原样保留，否则从记录恢复。
    pub fn finish_x64_bridge(&mut self, record: &X64BridgeRecord) {
        use zerocopy::IntoBytes;
        let session = Frame::X64_SESSION as usize..Frame::X64_SESSION_END as usize;
        let live = (self.xta64 != 0).then(|| {
            let mut bytes = [0; Frame::X64_SESSION_END as usize - Frame::X64_SESSION as usize];
            bytes.copy_from_slice(&self.as_bytes()[session.clone()]);
            bytes
        });
        let mut gpr = [0; 16];
        gpr.copy_from_slice(&self.gpr[..16]);
        let deferred = [self.gpr[19], self.gpr[20], self.gpr[21], self.gpr[22]];
        let tpidr = [self.tls[0], self.tls[1]];
        let q = self.q;
        self.reset(Isa::X64);
        self.tls = [tpidr[0], tpidr[1], record.segments[0], record.segments[1]];
        for (slot, &index) in X64BridgeRecord::CALLEE_SAVED.iter().enumerate() {
            gpr[index] = record.gpr[slot];
        }
        gpr[2] = gpr[1];
        self.gpr[..16].copy_from_slice(&gpr);
        self.deferred = deferred;
        self.pc = record.rip;
        self.flags = record.flags;
        self.fpcr = record.fpcr;
        self.fpsr = record.fpsr;
        self.q = q;
        self.as_mut_bytes()[session].copy_from_slice(live.as_ref().unwrap_or(&record.session));
    }

    pub fn resume_xta64(&mut self, event: Xta64Event) {
        let resume = self.xta64_resume.clone();
        self.reset(Isa::A64);
        let frame = self;
        frame.pc = resume.pc;
        frame.sp = resume.sp;
        frame.flags = resume.flags;
        frame.tls = resume.tls;
        frame.fpcr = resume.fpcr;
        frame.fpsr = resume.fpsr;
        frame.gpr[0] = event.exit as u64;
        frame.gpr[1] = event.detail;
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
        assert_eq!(frame.xta64_resume.pc, 0x9000);
        frame.export_x64emu(&mut bytes);
        assert_eq!(Frame::u64_at(&bytes, offset_of!(x64emu_s, ip)), 0x1234);
        frame.resume_xta64(Xta64Event {
            exit: Xta64Exit::Syscall,
            detail: 9,
        });
        assert_eq!(frame.isa(), Isa::A64);
        assert_eq!(frame.pc, 0x9000);
        assert_eq!(frame.sp, 0x8000);
        assert_eq!(frame.tls, [1, 2, 3, 4]);
        assert_eq!(frame.gpr[..2], [Xta64Exit::Syscall as u64, 9]);
    }

    #[test]
    fn bridge_return_takes_results_from_a64_and_callee_saved_state_from_the_record() {
        use zerocopy::FromZeros;
        let mut record = X64BridgeRecord::new_zeroed();
        record.rip = 0x6013;
        record.flags = 0x246;
        record.segments = [0x5555, 0x6666];
        record.gpr = core::array::from_fn(|slot| 0x100 + slot as u64);
        let mut owner = Frame::new(Isa::X64);
        owner.xta64 = 0x8000;
        owner.mxcsr = 0x9fc0;
        record.session.copy_from_slice(
            &zerocopy::IntoBytes::as_bytes(&owner)
                [Frame::X64_SESSION as usize..Frame::X64_SESSION_END as usize],
        );
        let returned = |live: bool| {
            let mut frame = Frame::new(Isa::A64);
            frame.gpr = core::array::from_fn(|index| 0x200 + index as u64);
            frame.gpr[0] = 42;
            frame.gpr[1] = 43;
            frame.gpr[19..23].copy_from_slice(&[9, 8, 7, 6]);
            frame.tls = [1, 2, 0, 0];
            frame.q[3] = [3; 16];
            frame.sp = 0x7000;
            if live {
                frame.xta64 = 0x9000;
            }
            frame.finish_x64_bridge(&record);
            frame
        };
        let frame = returned(false);
        assert_eq!(frame.isa(), Isa::X64);
        assert_eq!((frame.pc, frame.flags), (0x6013, 0x246));
        // RAX/RDX 来自 x0/x1；RCX、RSI、RDI、R8–R11 保持 A64 返回值。
        assert_eq!(frame.gpr[..4], [42, 43, 43, 0x100]);
        assert_eq!(frame.gpr[4..7], [0x101, 0x102, 0x206]);
        assert_eq!(frame.gpr[11..16], [0x20b, 0x103, 0x104, 0x105, 0x106]);
        assert_eq!(frame.deferred, [9, 8, 7, 6]);
        assert_eq!(frame.tls, [1, 2, 0x5555, 0x6666]);
        assert_eq!(frame.q[3], [3; 16], "vectors keep the A64 return values");
        assert_eq!((frame.xta64, frame.mxcsr), (0x8000, 0x9fc0));
        let frame = returned(true);
        assert_eq!(frame.xta64, 0x9000, "live session stays in the Frame");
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
