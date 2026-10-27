//! x64rt 控制现场与原生 Frame 的单向/往返转换。
#![forbid(unsafe_code)]

include!(concat!(env!("CARGO_MANIFEST_DIR"), "/abi/x64rt.rs"));

use crate::{source::Isa, state::Frame};

impl Frame {
    pub fn from_x64rt(state: &X64State, window_base: u64, control: u64) -> Self {
        let mut frame = Self::new(Isa::X64);
        frame.gpr[..16].copy_from_slice(&state.gpr);
        frame.pc = state.pc;
        frame.flags = state.flags;
        frame.tls = state.tls;
        frame.deferred = state.deferred;
        frame.q[..16].copy_from_slice(&state.q);
        frame.x87_status = state.x87_status;
        frame.x87_selectors = state.x87_selectors;
        frame.x87_ip = state.x87_ip;
        frame.x87_dp = state.x87_dp;
        frame.mxcsr = state.mxcsr;
        frame.x87 = state.x87;
        frame.fpcr = state.fpcr;
        frame.fpsr = state.fpsr;
        frame.window_base = window_base;
        frame.x64rt = control;
        frame
    }

    pub fn from_a64rt(state: &A64State, window_base: u64, control: u64) -> Self {
        let mut frame = Self::new(Isa::A64);
        frame.gpr = state.gpr;
        frame.sp = state.sp;
        frame.pc = state.pc;
        frame.flags = state.flags;
        frame.tls = state.tls;
        frame.q = state.q;
        frame.fpcr = state.fpcr;
        frame.fpsr = state.fpsr;
        frame.window_base = window_base;
        frame.x64rt = control;
        frame
    }

    pub fn export_x64rt(&self) -> X64State {
        X64State {
            gpr: core::array::from_fn(|index| self.gpr[index]),
            pc: self.pc,
            flags: self.flags,
            tls: self.tls,
            deferred: self.deferred,
            q: core::array::from_fn(|index| self.q[index]),
            x87_status: self.x87_status,
            x87_selectors: self.x87_selectors,
            x87_ip: self.x87_ip,
            x87_dp: self.x87_dp,
            mxcsr: self.mxcsr,
            x87: self.x87,
            fpcr: self.fpcr,
            fpsr: self.fpsr,
            padding: 0,
        }
    }

    pub fn export_a64rt(&self) -> A64State {
        A64State {
            gpr: self.gpr,
            sp: self.sp,
            pc: self.pc,
            flags: self.flags,
            tls: self.tls,
            q: self.q,
            fpcr: self.fpcr,
            fpsr: self.fpsr,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zerocopy::{FromBytes, IntoBytes};

    #[test]
    fn control_identity_and_serialized_layout_roundtrip() {
        let control = X64rtControl::new(0x1234, 0x5678);
        assert_eq!(control.magic, X64RT_MAGIC);
        assert_eq!(control.version, X64RT_VERSION);
        assert_eq!(control.active, X64RT_ACTIVE_A64);
        assert_eq!(control.control_size as usize, size_of::<X64rtControl>());
        let decoded = X64rtControl::read_from_bytes(control.as_bytes()).unwrap();
        assert_eq!(decoded.syscall_gate, 0x1234);
        assert_eq!(decoded.fault_gate, 0x5678);
        assert_eq!(decoded.active, X64RT_ACTIVE_A64);
    }

    #[test]
    fn a64_state_roundtrip_preserves_the_complete_architecture_frame() {
        let mut original = Frame::new(Isa::A64);
        original.gpr = core::array::from_fn(|index| 0x1000 + index as u64);
        original.sp = 0x2000;
        original.pc = 0x3000;
        original.flags = 0x4000;
        original.tls = [1, 2, 3, 4];
        original.q = core::array::from_fn(|index| [index as u8; 16]);
        original.fpcr = 0x5000;
        original.fpsr = 0x6000;
        let restored = Frame::from_a64rt(&original.export_a64rt(), 0x7000, 0x8000);
        assert_eq!(restored.gpr, original.gpr);
        assert_eq!(restored.sp, original.sp);
        assert_eq!(restored.pc, original.pc);
        assert_eq!(restored.flags, original.flags);
        assert_eq!(restored.tls, original.tls);
        assert_eq!(restored.q, original.q);
        assert_eq!(restored.fpcr, original.fpcr);
        assert_eq!(restored.fpsr, original.fpsr);
        assert_eq!(restored.window_base, 0x7000);
        assert_eq!(restored.x64rt, 0x8000);
    }

    #[test]
    fn x64_state_roundtrip_preserves_deferred_flags_and_only_x64_registers() {
        let mut original = Frame::new(Isa::X64);
        original.gpr[..16].copy_from_slice(&core::array::from_fn::<u64, 16, _>(|index| {
            index as u64 + 1
        }));
        original.pc = 0x1234;
        original.flags = 0x202;
        original.tls = [4, 3, 2, 1];
        original.deferred = [5, 6, 7, 8];
        original.q[..16].copy_from_slice(&core::array::from_fn::<[u8; 16], 16, _>(|index| {
            [index as u8; 16]
        }));
        original.x87_status = 0x1234_5678_9abc_def0;
        original.x87_selectors = 0x3456_789a;
        original.x87_ip = 0x1122_3344_5566_7788;
        original.x87_dp = 0x8877_6655_4433_2211;
        original.mxcsr = 0x9fc0;
        original.x87 = core::array::from_fn(|index| [0xa0 + index as u8; 16]);
        original.fpcr = 0x9000;
        original.fpsr = 0xa000;
        let restored = Frame::from_x64rt(&original.export_x64rt(), 0xb000, 0xc000);
        assert_eq!(restored.gpr, original.gpr);
        assert_eq!(restored.pc, original.pc);
        assert_eq!(restored.flags, original.flags);
        assert_eq!(restored.tls, original.tls);
        assert_eq!(restored.deferred, original.deferred);
        assert_eq!(restored.q, original.q);
        assert_eq!(restored.x87_status, original.x87_status);
        assert_eq!(restored.x87_selectors, original.x87_selectors);
        assert_eq!(restored.x87_ip, original.x87_ip);
        assert_eq!(restored.x87_dp, original.x87_dp);
        assert_eq!(restored.mxcsr, original.mxcsr);
        assert_eq!(restored.x87, original.x87);
        assert_eq!(restored.fpcr, original.fpcr);
        assert_eq!(restored.fpsr, original.fpsr);
        assert_eq!(restored.window_base, 0xb000);
        assert_eq!(restored.x64rt, 0xc000);
    }
}
