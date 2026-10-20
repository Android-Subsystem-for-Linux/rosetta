//! 合成 libc 现场只用于 UAPI 解析，真实内核交付仍由设备故障探针验证。

mod extra;
mod malformed;

use super::{records::*, *};

const FPSR: u32 = 0x0800_009f;
const FPCR: u32 = 0x0040_0000;

struct Fixture {
    context: Box<libc::ucontext_t>,
    offset: usize,
}

impl Fixture {
    fn new() -> Self {
        let mut context: Box<libc::ucontext_t> = Box::new(unsafe { core::mem::zeroed() });
        context.uc_mcontext.regs = core::array::from_fn(|i| 0x1234_0000_0000_0000 | i as u64);
        context.uc_mcontext.sp = 0x1111_2222_3333_4440;
        context.uc_mcontext.pc = 0x5555_6666_7777_8888;
        context.uc_mcontext.pstate = 0xa120_1000;
        Self { context, offset: 0 }
    }

    fn data(&mut self) -> &mut [u8] {
        unsafe {
            std::slice::from_raw_parts_mut(
                (&mut self.context.uc_mcontext as *mut libc::mcontext_t)
                    .cast::<u8>()
                    .add(RECORDS_OFFSET),
                RECORDS_BYTES,
            )
        }
    }

    fn header(&mut self, offset: usize, magic: u32, size: u32) {
        self.data()[offset..offset + 4].copy_from_slice(&magic.to_ne_bytes());
        self.data()[offset + 4..offset + 8].copy_from_slice(&size.to_ne_bytes());
    }

    fn record(&mut self, magic: u32, bytes: usize) -> &mut [u8] {
        assert!(bytes >= 16 && bytes.is_multiple_of(16));
        let offset = self.offset;
        self.header(offset, magic, bytes as u32);
        self.offset += bytes;
        &mut self.data()[offset..offset + bytes]
    }

    fn fpsimd(&mut self) {
        let record = self.record(FPSIMD_MAGIC, FPSIMD_BYTES);
        record[8..12].copy_from_slice(&FPSR.to_ne_bytes());
        record[12..16].copy_from_slice(&FPCR.to_ne_bytes());
        for (i, q) in Self::q().into_iter().enumerate() {
            record[16 + i * 16..32 + i * 16].copy_from_slice(&q);
        }
    }

    fn esr(&mut self, value: u64) {
        self.record(ESR_MAGIC, 16)[8..16].copy_from_slice(&value.to_ne_bytes());
    }

    fn q() -> [[u8; 16]; 32] {
        core::array::from_fn(|i| core::array::from_fn(|j| (i * 7 + j * 13 + 1) as u8))
    }

    fn capture(&mut self) -> Result<NativeState, ContextError> {
        SignalContext::new(&mut self.context).capture()
    }

    fn expected(&self, syndrome: Option<u64>) -> NativeState {
        NativeState {
            gpr: self.context.uc_mcontext.regs,
            sp: self.context.uc_mcontext.sp,
            pc: self.context.uc_mcontext.pc,
            flags: self.context.uc_mcontext.pstate,
            q: Self::q(),
            fpcr: u64::from(FPCR),
            fpsr: u64::from(FPSR),
            syndrome,
        }
    }
}

#[test]
fn fpsimd_esr_order_and_absence_preserve_the_complete_native_context() {
    for syndrome in [None, Some(0), Some(0x9600_0045), Some(u64::MAX)] {
        for esr_first in [false, true] {
            let mut input = Fixture::new();
            input.record(0x1234_5678, 16);
            if esr_first && let Some(value) = syndrome {
                input.esr(value);
            }
            input.fpsimd();
            input.record(0x1234_5679, 32);
            if !esr_first && let Some(value) = syndrome {
                input.esr(value);
            }
            input.record(0x1234_567a, 16);
            assert_eq!(input.capture().unwrap(), input.expected(syndrome));
        }
    }
}

#[test]
fn absent_fpsimd_is_an_explicit_error_even_with_an_esr() {
    for syndrome in [None, Some(0), Some(1)] {
        let mut input = Fixture::new();
        if let Some(value) = syndrome {
            input.esr(value);
        }
        assert_eq!(input.capture(), Err(ContextError::Fpsimd));
    }
}

#[test]
fn redirect_only_changes_the_native_pc_and_frame_carrier() {
    let mut input = Fixture::new();
    input.fpsimd();
    input.esr(0x1234);
    let mut expected = input.expected(Some(0x1234));
    expected.pc = 0x8765;
    expected.gpr[28] = 0x4321;
    let mut context = SignalContext::new(&mut input.context);
    context.redirect(expected.pc, expected.gpr[28]);
    assert_eq!(context.capture().unwrap(), expected);
}
