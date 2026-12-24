//! 原生 A64 载入扩展与基址写回的独立对照。

use super::*;

#[test]
fn signed_load_and_indexed_writeback_match_native_a64() {
    let mut memory = memory::<2048>();
    let pointer = unsafe { memory.as_mut_ptr().add(513) };
    let mut harness = Harness::new("native-reference");
    for pattern in [
        0u64,
        0x7f,
        0x80,
        0xff,
        0x7fff,
        0x8000,
        0xffff,
        0x7fff_ffff,
        0x8000_0000,
        0xffff_ffff,
    ] {
        memory[512..520].copy_from_slice(&pattern.to_le_bytes());
        for (kind, word) in [
            0x389f_f020u32,
            0x38df_f020,
            0x789f_f020,
            0x78df_f020,
            0xb89f_f020,
        ]
        .into_iter()
        .enumerate()
        {
            let result: u64;
            unsafe {
                match kind {
                    0 => {
                        core::arch::asm!("ldursb {result}, [{pointer}, #-1]", result=out(reg)result, pointer=in(reg)pointer, options(readonly,nostack))
                    }
                    1 => {
                        core::arch::asm!("ldursb {result:w}, [{pointer}, #-1]", result=out(reg)result, pointer=in(reg)pointer, options(readonly,nostack))
                    }
                    2 => {
                        core::arch::asm!("ldursh {result}, [{pointer}, #-1]", result=out(reg)result, pointer=in(reg)pointer, options(readonly,nostack))
                    }
                    3 => {
                        core::arch::asm!("ldursh {result:w}, [{pointer}, #-1]", result=out(reg)result, pointer=in(reg)pointer, options(readonly,nostack))
                    }
                    _ => {
                        core::arch::asm!("ldursw {result}, [{pointer}, #-1]", result=out(reg)result, pointer=in(reg)pointer, options(readonly,nostack))
                    }
                }
            }
            let mut frame = initial();
            frame.gpr[1] = 513;
            assert_eq!(
                harness.execute(word, &mut frame, &mut memory),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_eq!(frame.gpr[0], result);
        }
    }
    for pre in [true, false] {
        let mut native_base = unsafe { memory.as_mut_ptr().add(512) };
        let result: u64;
        unsafe {
            if pre {
                core::arch::asm!("ldr {result}, [{base}, #8]!", result=out(reg)result, base=inout(reg)native_base, options(readonly,nostack));
            } else {
                core::arch::asm!("ldr {result}, [{base}], #8", result=out(reg)result, base=inout(reg)native_base, options(readonly,nostack));
            }
        }
        let word = if pre { 0xf840_8c20 } else { 0xf840_8420 };
        let mut frame = initial();
        frame.gpr[1] = 512;
        assert_eq!(
            harness.execute(word, &mut frame, &mut memory),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(frame.gpr[0], result);
        assert_eq!(frame.gpr[1], native_base as u64 - memory.as_ptr() as u64);
    }
}
