#![no_std]

pub mod abi;
pub mod xta64;

pub mod ffi {
    #![allow(
        dead_code,
        non_camel_case_types,
        non_snake_case,
        non_upper_case_globals,
        clippy::all
    )]
    include!(concat!(env!("OUT_DIR"), "/wine_imports.rs"));
}

#[cfg(target_os = "windows")]
#[panic_handler]
fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
    // SAFETY: 无 CRT PE DLL 中不可展开，触发架构陷阱立即中止。
    unsafe {
        core::arch::asm!("brk #0xf000", options(noreturn, nostack));
    }
}

#[cfg(test)]
mod tests {
    use super::abi::*;
    use core::mem::size_of;

    #[test]
    fn rflags_nzcv_round_trip() {
        for mask in 0u32..16 {
            let nzcv = mask << 28;
            let rflags = nzcv_to_rflags(nzcv);
            assert_eq!(rflags & 0x2, 0x2, "bit 1 must stay set");
            assert_eq!(rflags & (1 << 10), 0, "DF must stay clear");
            assert_eq!(rflags_to_nzcv(rflags), nzcv);
        }
        assert_eq!(
            rflags_to_nzcv(0x2 | 1 | (1 << 6) | (1 << 7) | (1 << 11)),
            0xf000_0000
        );
    }

    #[test]
    fn ftw_abridged_round_trip() {
        for abridged in [0x00u8, 0xff, 0x01, 0x80, 0x5a, 0xa5] {
            let full = abridged_to_full_ftw(abridged);
            assert_eq!(full_to_abridged_ftw(full), abridged);
        }
        assert_eq!(abridged_to_full_ftw(0x00), 0xffff);
        assert_eq!(abridged_to_full_ftw(0xff), 0x0000);
    }

    #[test]
    fn context_amd64_and_arm64_mapping_round_trip() {
        let mut state = Arm64EcThreadState {
            view: Default::default(),
            _pad: 0,
            registers: Default::default(),
            segments: Default::default(),
            floating_point: Default::default(),
        };
        state.init(0x7000_1000, 0x7000_2000);
        for i in 0..16 {
            state.registers.gpr[i] = 0x1000 + i as u64;
            state.registers.vectors[i] = [i as u8 + 1; 16];
            state.registers.vectors[16 + i] = [0xa0 + i as u8; 16];
        }
        state.registers.pc = 0x1400_1234;
        state.registers.flags = 0x2 | 1 | (1 << 6); // CF | ZF
        // TOP = 2, ST(0) = physical slot 2
        state.floating_point.status =
            0x037f | ((2u64 << 11) << 16) | (u64::from(abridged_to_full_ftw(0x04)) << 32);
        state.floating_point.mxcsr = 0x9fc0;
        state.floating_point.values[2][..10].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);

        let mut ctx = ContextAmd64::default();
        state_to_context_amd64(&state, &mut ctx);
        assert_eq!(ctx.rip, 0x1400_1234);
        assert_eq!(ctx.mx_csr, 0x9fc0);
        assert_eq!(
            ctx.flt_save.float_registers[0][..10],
            [1, 2, 3, 4, 5, 6, 7, 8, 9, 10]
        );

        let mut restored = Arm64EcThreadState {
            view: Default::default(),
            _pad: 0,
            registers: Default::default(),
            segments: Default::default(),
            floating_point: Default::default(),
        };
        restored.init(0x7000_1000, 0);
        context_amd64_to_state(&ctx, &mut restored);
        assert_eq!(restored.registers.gpr, state.registers.gpr);
        assert_eq!(restored.registers.pc, state.registers.pc);
        assert_eq!(restored.registers.flags, state.registers.flags);
        assert_eq!(
            restored.registers.vectors[..16],
            state.registers.vectors[..16]
        );
        assert_eq!(restored.floating_point.mxcsr, 0x9fc0);
        assert_eq!(
            restored.floating_point.values[2][..10],
            [1, 2, 3, 4, 5, 6, 7, 8, 9, 10]
        );

        let mut arm = Arm64NtContext::default();
        state_to_arm64_context(&state, 0x7000_1000, &mut arm);
        assert_eq!(arm.x[8], state.registers.gpr[0]); // RAX -> x8
        assert_eq!(arm.x[0], state.registers.gpr[1]); // RCX -> x0
        assert_eq!(arm.x[4], state.registers.gpr[10]); // R10 -> x4
        assert_eq!(arm.x[18], 0x7000_1000);
        assert_eq!(arm.sp, state.registers.gpr[4]);
        assert_eq!(arm.pc, state.registers.pc);
        assert_eq!(arm.cpsr, rflags_to_nzcv(state.registers.flags));

        // 验证 CONTEXT_EX + XSTATE YMM 高 128 位导出
        #[repr(C, align(16))]
        struct FullXStateBuf {
            ctx: ContextAmd64,
            ex: ContextEx,
            _pad: [u8; 8],
            xstate: XStateArea,
        }
        let mut buf = FullXStateBuf {
            ctx: ContextAmd64::default(),
            ex: ContextEx {
                all: ContextChunk::default(),
                legacy: ContextChunk::default(),
                xstate: ContextChunk {
                    offset: (size_of::<ContextEx>() + 8) as i32,
                    length: size_of::<XStateArea>() as u32,
                },
            },
            _pad: [0; 8],
            xstate: XStateArea {
                mask: 0,
                compaction_mask: 0,
                reserved: [0; 6],
                ymm_high: [[0; 16]; 16],
            },
        };
        buf.ctx.context_flags = CONTEXT_AMD64_FULL | CONTEXT_AMD64_XSTATE;
        // SAFETY: `buf` 按 Windows 规范将 `ContextEx` 紧置于 `ContextAmd64` 后且 `xstate` 有效。
        unsafe { export_amd64_xstate(&state, &mut buf.ctx) };
        assert_eq!(buf.xstate.mask & XSTATE_MASK_AVX, XSTATE_MASK_AVX);
        assert_eq!(buf.xstate.ymm_high, state.registers.vectors[16..32]);
    }

    #[test]
    fn wow64_context_round_trip_and_masked_copy() {
        let mut state = Wow64ThreadState {
            view: Default::default(),
            in_simulation: Default::default(),
            _pad: [0; 23],
            registers: Default::default(),
            segments: Default::default(),
            floating_point: Default::default(),
        };
        state.init(0);
        state.registers.gpr[0] = 0x1111_2222;
        state.registers.gpr[4] = 0x0019_ff00;
        state.registers.pc = 0x0040_1000;
        state.registers.flags = 0x246;
        state.registers.vectors[3] = [0x33; 16];
        state.floating_point.mxcsr = 0x1fa0;
        state.floating_point.status = 0x027f | (1u64 << 11 << 16) | (0xfff3u64 << 32);
        state.floating_point.values[1][..10].copy_from_slice(&[9, 8, 7, 6, 5, 4, 3, 2, 1, 0]);

        let mut ctx = Wow64Context::default();
        state_to_wow64_context(&state, &mut ctx);
        assert_eq!(ctx.eax, 0x1111_2222);
        assert_eq!(ctx.esp, 0x0019_ff00);
        assert_eq!(ctx.eip, 0x0040_1000);
        assert_eq!(
            ctx.float_save.register_area[..10],
            [9, 8, 7, 6, 5, 4, 3, 2, 1, 0]
        );

        let mut dst = Wow64Context::default();
        copy_wow64_context_masked(&mut dst, &ctx, CONTEXT_I386_INTEGER);
        assert_eq!(dst.eax, 0x1111_2222);
        assert_eq!(dst.eip, 0);

        let mut back = Wow64ThreadState {
            view: Default::default(),
            in_simulation: Default::default(),
            _pad: [0; 23],
            registers: Default::default(),
            segments: Default::default(),
            floating_point: Default::default(),
        };
        back.init(0);
        wow64_context_to_state(&ctx, &mut back);
        assert_eq!(back.registers.gpr[0], 0x1111_2222);
        assert_eq!(back.registers.gpr[4], 0x0019_ff00);
        assert_eq!(back.registers.pc, 0x0040_1000);
        assert_eq!(back.registers.vectors[3], [0x33; 16]);
        assert_eq!(back.floating_point.mxcsr, 0x1fa0);
        assert_eq!(
            back.floating_point.values[1][..10],
            [9, 8, 7, 6, 5, 4, 3, 2, 1, 0]
        );
    }

    #[test]
    fn processor_features_match_shim_cpuid_model() {
        assert_eq!(is_processor_feature_present(10, true), 1); // SSE2
        assert_eq!(is_processor_feature_present(14, true), 1); // CMPXCHG16B on x64
        assert_eq!(is_processor_feature_present(14, false), 0); // no CMPXCHG16B on x86
        assert_eq!(is_processor_feature_present(38, true), 1); // SSE4.2
        assert_eq!(is_processor_feature_present(39, true), 0); // AVX not yet advertised

        let mut info = SystemCpuInformation {
            processor_architecture: 0,
            processor_level: 0,
            processor_revision: 0,
            maximum_processors: 8,
            processor_feature_bits: 0,
        };
        update_processor_information(&mut info, true);
        assert_eq!(info.processor_architecture, 9);
        assert_eq!(info.maximum_processors, 8);
        assert_ne!(info.processor_feature_bits & 0x0080_0000, 0);
    }
}
