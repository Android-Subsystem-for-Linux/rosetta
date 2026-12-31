#![no_std]

pub mod abi;
pub mod convert;
pub mod env;
pub mod exception;
pub mod pe;
pub mod xta64;

#[cfg(target_os = "windows")]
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
    use super::{abi::*, convert::*};
    use asl_abi_shim::{EXECUTION_SEG_ES, EXECUTION_SEG_GS, encode_segment_load};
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
        let mut state = Arm64EcThreadState::default();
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

        let mut restored = Arm64EcThreadState::default();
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

        // 验证 state_to_arm64_context 清零未映射宿主寄存器槽位，且 arm64_exit_fault_to_state 对称重建。
        let mut arm = Arm64NtContext {
            lr: 0xdead_beef,
            ..Default::default()
        };
        arm.x[10] = 0xcafe_babe;
        state_to_arm64_context(&state, 0x7000_1000, &mut arm);
        assert_eq!(arm.x[8], state.registers.gpr[0]); // RAX -> x8
        assert_eq!(arm.x[0], state.registers.gpr[1]); // RCX -> x0
        assert_eq!(arm.x[4], state.registers.gpr[10]); // R10 -> x4
        assert_eq!(arm.x[18], 0x7000_1000);
        assert_eq!((arm.lr, arm.x[10]), (0, 0));
        assert_eq!(arm.sp, state.registers.gpr[4]);
        assert_eq!(arm.pc, state.registers.pc);
        assert_eq!(arm.cpsr, rflags_to_nzcv(state.registers.flags));

        let mut exit_nctx = arm;
        exit_nctx.x[16] = state.registers.gpr[4];
        exit_nctx.x[9] = state.registers.pc;
        exit_nctx.x[6] = u64::from(rflags_to_nzcv(state.registers.flags));
        let mut rebuilt = Arm64EcThreadState::default();
        arm64_exit_fault_to_state(&exit_nctx, &mut rebuilt);
        assert_eq!(rebuilt.registers.gpr, state.registers.gpr);
        assert_eq!(rebuilt.registers.pc, state.registers.pc);
        assert_eq!(rebuilt.registers.flags, state.registers.flags);

        // 验证 CONTEXT_EX + XSTATE YMM 高 128 位双向导出/导入，以及 compaction 掩码拒绝。
        #[repr(C, align(16))]
        struct FullXStateBuf {
            ctx: ContextAmd64,
            ex: ContextEx,
            xstate: XStateArea,
        }
        let mut buf = FullXStateBuf {
            ctx: ContextAmd64::default(),
            ex: ContextEx {
                all: ContextChunk::default(),
                legacy: ContextChunk::default(),
                xstate: ContextChunk {
                    offset: size_of::<ContextEx>() as i32,
                    length: size_of::<XStateArea>() as u32,
                },
                _pad: 0,
            },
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

        let mut imported = Arm64EcThreadState::default();
        // SAFETY: 同上。
        unsafe { import_amd64_xstate(&buf.ctx, &mut imported) };
        assert_eq!(
            imported.registers.vectors[16..32],
            state.registers.vectors[16..32]
        );

        // CONTEXT_AMD64_CONTROL 单独置位时不得覆写 RBP（RBP 属 CONTEXT_AMD64_INTEGER）。
        let mut ctrl = ContextAmd64 {
            context_flags: CONTEXT_AMD64_CONTROL,
            rip: 0x1400_5678,
            ..Default::default()
        };
        ctrl.gpr[4] = 0x7000_ffe0;
        ctrl.gpr[5] = 0xdead_beef;
        let saved_rbp = restored.registers.gpr[5];
        context_amd64_to_state(&ctrl, &mut restored);
        assert_eq!(restored.registers.gpr[4], 0x7000_ffe0);
        assert_eq!(restored.registers.gpr[5], saved_rbp);
        assert_eq!(restored.registers.pc, 0x1400_5678);
    }

    #[test]
    fn xstate_helpers_ignore_contexts_without_xstate_bit() {
        // 复现 KiUserExceptionDispatcher 中紧邻 ContextAmd64 后方为 ARM64_NT_CONTEXT
        //（偏移 +0x10 落入 X[1]=RDX=0x2222_2222_2222_2222）的场景：未置 0x40 时绝不得解引用。
        #[repr(C, align(16))]
        struct PoisonTailCtx {
            ctx: ContextAmd64,
            tail: [u64; 8],
        }
        let mut buf = PoisonTailCtx {
            ctx: ContextAmd64 {
                context_flags: CONTEXT_AMD64_FULL | CONTEXT_AMD64_SEGMENTS,
                ..Default::default()
            },
            tail: [0x2222_2222_2222_2222; 8],
        };
        let mut state = Arm64EcThreadState::default();
        state.init(0x7ffe_0000, 0);
        state.registers.vectors[16] = [0xab; 16];

        // SAFETY: `ctx.context_flags` 未置 `CONTEXT_AMD64_XSTATE` 完整位，`locate_avx_xstate` 须直接返回 `None`。
        unsafe {
            export_amd64_xstate(&state, &mut buf.ctx);
            import_amd64_xstate(&buf.ctx, &mut state);
        }
        assert_eq!(buf.tail, [0x2222_2222_2222_2222; 8]);
        assert_eq!(state.registers.vectors[16], [0xab; 16]);

        // 跨架构基位隔离：传入 `CONTEXT_ARM64_FULL` 不得误命中 `CONTEXT_AMD64_*` 子段。
        let mut wrong_arch = ContextAmd64 {
            context_flags: CONTEXT_ARM64_FULL,
            rip: 0xdead_beef,
            ..Default::default()
        };
        wrong_arch.gpr[0] = 0x1234;
        state.registers.gpr[0] = 0x9999;
        state.registers.pc = 0x1400_0000;
        context_amd64_to_state(&wrong_arch, &mut state);
        assert_eq!(state.registers.gpr[0], 0x9999);
        assert_eq!(state.registers.pc, 0x1400_0000);
    }

    #[test]
    fn arm64ec_segment_load_commits_selector_pc_rsp_and_preserves_teb_gs() {
        let mut state = Arm64EcThreadState::default();
        let teb = 0x0000_7ffe_1000u64;
        state.init(teb, 0);
        state.registers.pc = 0x1400_1000;
        state.registers.gpr[4] = 0x0000_0020_0000;
        state.segments.selectors[EXECUTION_SEG_ES as usize] = 0x2b;
        state.segments.selectors[EXECUTION_SEG_GS as usize] = 0x2b;

        apply_arm64ec_segment_load(
            &mut state,
            encode_segment_load(EXECUTION_SEG_ES, 0, 2, 0),
            teb,
        );
        apply_arm64ec_segment_load(
            &mut state,
            encode_segment_load(EXECUTION_SEG_GS, 0, 2, 8),
            teb,
        );
        apply_arm64ec_segment_load(&mut state, encode_segment_load(7, 0x1234, 3, 0), teb);
        assert_eq!(state.segments.selectors[EXECUTION_SEG_ES as usize], 0);
        assert_eq!(state.segments.selectors[EXECUTION_SEG_GS as usize], 0);
        assert_eq!(state.registers.pc, 0x1400_1007);
        assert_eq!(state.registers.gpr[4], 0x0000_0020_0008);
        assert_eq!(state.segments.gs, teb);
    }

    #[test]
    fn wow64_context_round_trip() {
        let mut state = Wow64ThreadState::default();
        state.init(0);
        state.registers.gpr[0] = 0x1111_2222;
        state.registers.gpr[4] = 0x0019_ff00;
        state.registers.pc = 0x0040_1000;
        state.registers.flags = 0x246;
        state.registers.vectors[3] = [0x33; 16];
        state.floating_point.mxcsr = 0x1fa0;
        state.floating_point.ip = 0x0040_2222;
        state.floating_point.dp = 0x0019_3333;
        state.floating_point.selectors = 0x002b_0023;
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

        let mut back = Wow64ThreadState::default();
        back.init(0);
        wow64_context_to_state(&ctx, &mut back);
        assert_eq!(back.registers.gpr[0], 0x1111_2222);
        assert_eq!(back.registers.gpr[4], 0x0019_ff00);
        assert_eq!(back.registers.pc, 0x0040_1000);
        assert_eq!(back.registers.vectors[3], [0x33; 16]);
        assert_eq!(back.floating_point.mxcsr, 0x1fa0);
        assert_eq!(
            (
                back.floating_point.ip,
                back.floating_point.dp,
                back.floating_point.selectors
            ),
            (0x0040_2222, 0x0019_3333, 0x002b_0023)
        );
        assert_eq!(
            back.floating_point.values[1][..10],
            [9, 8, 7, 6, 5, 4, 3, 2, 1, 0]
        );

        // 未置 CONTEXT_I386_EXTENDED_REGISTERS 时 wow64_fpu_to_state 不得覆写 XMM/MXCSR。
        let mut fp_only = Wow64Context {
            context_flags: CONTEXT_I386_FLOATING_POINT,
            ..Default::default()
        };
        fp_only.extended_registers.fill(0xaa);
        let prev_xmm3 = back.registers.vectors[3];
        let prev_mxcsr = back.floating_point.mxcsr;
        wow64_fpu_to_state(&fp_only, &mut back);
        assert_eq!(back.registers.vectors[3], prev_xmm3);
        assert_eq!(back.floating_point.mxcsr, prev_mxcsr);
    }

    #[test]
    fn processor_features_match_shim_cpuid_model() {
        assert_eq!(is_processor_feature_present(10, true, false), 1); // SSE2
        assert_eq!(is_processor_feature_present(14, true, false), 1); // CMPXCHG16B on x64
        assert_eq!(is_processor_feature_present(14, false, false), 0); // no CMPXCHG16B on x86
        assert_eq!(is_processor_feature_present(32, true, true), 1); // RDTSCP always on
        assert_eq!(is_processor_feature_present(38, true, false), 1); // SSE4.2
        assert_eq!(is_processor_feature_present(60, false, true), 1); // BMI2 always on
        // XSAVE(17) / AVX(39) / AVX2(40) 受 disable_avx 门控
        for feat in [17, 39, 40] {
            assert_eq!(is_processor_feature_present(feat, true, false), 1);
            assert_eq!(is_processor_feature_present(feat, false, false), 1);
            assert_eq!(is_processor_feature_present(feat, true, true), 0);
            assert_eq!(is_processor_feature_present(feat, false, true), 0);
        }

        const CPU_FEATURE_XSAVE: u32 = 0x0080_0000;
        let mut info = SystemCpuInformation {
            processor_architecture: 0,
            processor_level: 0,
            processor_revision: 0,
            maximum_processors: 8,
            processor_feature_bits: 0,
        };
        update_processor_information(&mut info, true, false);
        assert_eq!(info.processor_architecture, 9);
        assert_eq!(info.maximum_processors, 8);
        assert_ne!(info.processor_feature_bits & 0x0100_0000, 0); // SSE4.1
        assert_ne!(info.processor_feature_bits & 0x0200_0000, 0); // SSE4.2
        assert_ne!(info.processor_feature_bits & 0x2000_0000, 0); // NX
        assert_ne!(info.processor_feature_bits & 0x0010_0000, 0); // CX128
        assert_ne!(info.processor_feature_bits & 0x0000_1000, 0); // SEP
        assert_eq!(
            info.processor_feature_bits & CPU_FEATURE_XSAVE,
            CPU_FEATURE_XSAVE
        );
        // bit 30/31 为 KF_GLOBAL_32BIT_{EXECUTE,NOEXECUTE}，不得误用于 AVX/AVX2。
        assert_eq!(info.processor_feature_bits & 0xc000_0000, 0);

        let mut info_no_avx = info;
        update_processor_information(&mut info_no_avx, true, true);
        assert_eq!(info_no_avx.processor_feature_bits & CPU_FEATURE_XSAVE, 0);

        let mut info32 = info;
        update_processor_information(&mut info32, false, false);
        assert_eq!(info32.processor_architecture, 0);
        assert_eq!(info32.processor_feature_bits & 0x0000_1000, 0); // no SEP on x86
        assert_eq!(info32.processor_feature_bits & 0x0010_0000, 0); // no CX128 on x86
        assert_eq!(
            info32.processor_feature_bits & CPU_FEATURE_XSAVE,
            CPU_FEATURE_XSAVE
        );
        assert_eq!(info32.processor_feature_bits & 0xc000_0000, 0);
    }

    #[test]
    fn pe_resolves_arm64ec_export_and_chpe_redirection() {
        use super::pe::resolve_arm64ec_export;

        let image_base = 0x1_8000_0000u64;
        let pe = 0x80usize;
        let opt = pe + 24;
        let exp_rva = 0x200usize;
        let names_rva = 0x240usize;
        let ords_rva = 0x250usize;
        let funcs_rva = 0x260usize;
        let sym1_rva = 0x280usize;
        let sym2_rva = 0x2b0usize;
        let lc_rva = 0x300usize;
        let chpe_rva = 0x400usize;
        let redir_rva = 0x480usize;
        let export_fn_rva = 0x500u32;
        let unredir_fn_rva = 0x540u32;
        let native_target_rva = 0x600u32;

        let mut img = [0u8; 0x800];
        img[0..2].copy_from_slice(b"MZ");
        img[0x3c..0x40].copy_from_slice(&(pe as u32).to_le_bytes());
        img[pe..pe + 4].copy_from_slice(b"PE\0\0");
        img[opt..opt + 2].copy_from_slice(&0x20bu16.to_le_bytes());
        img[opt + 0x6c..opt + 0x70].copy_from_slice(&16u32.to_le_bytes());
        img[opt + 0x70..opt + 0x74].copy_from_slice(&(exp_rva as u32).to_le_bytes());
        img[opt + 0x74..opt + 0x78].copy_from_slice(&0x100u32.to_le_bytes());
        img[opt + 0xc0..opt + 0xc4].copy_from_slice(&(lc_rva as u32).to_le_bytes());
        img[opt + 0xc4..opt + 0xc8].copy_from_slice(&0xd0u32.to_le_bytes());

        img[exp_rva + 20..exp_rva + 24].copy_from_slice(&2u32.to_le_bytes());
        img[exp_rva + 24..exp_rva + 28].copy_from_slice(&2u32.to_le_bytes());
        img[exp_rva + 28..exp_rva + 32].copy_from_slice(&(funcs_rva as u32).to_le_bytes());
        img[exp_rva + 32..exp_rva + 36].copy_from_slice(&(names_rva as u32).to_le_bytes());
        img[exp_rva + 36..exp_rva + 40].copy_from_slice(&(ords_rva as u32).to_le_bytes());

        img[names_rva..names_rva + 4].copy_from_slice(&(sym1_rva as u32).to_le_bytes());
        img[names_rva + 4..names_rva + 8].copy_from_slice(&(sym2_rva as u32).to_le_bytes());
        img[ords_rva..ords_rva + 2].copy_from_slice(&0u16.to_le_bytes());
        img[ords_rva + 2..ords_rva + 4].copy_from_slice(&1u16.to_le_bytes());
        img[funcs_rva..funcs_rva + 4].copy_from_slice(&export_fn_rva.to_le_bytes());
        img[funcs_rva + 4..funcs_rva + 8].copy_from_slice(&unredir_fn_rva.to_le_bytes());

        let sym1 = b"KiUserExceptionDispatcher\0";
        img[sym1_rva..sym1_rva + sym1.len()].copy_from_slice(sym1);
        let sym2 = b"OtherExport\0";
        img[sym2_rva..sym2_rva + sym2.len()].copy_from_slice(sym2);

        img[lc_rva..lc_rva + 4].copy_from_slice(&0xd0u32.to_le_bytes());
        img[lc_rva + 0xc8..lc_rva + 0xd0]
            .copy_from_slice(&(image_base + chpe_rva as u64).to_le_bytes());
        img[chpe_rva..chpe_rva + 4].copy_from_slice(&2u32.to_le_bytes());
        img[chpe_rva + 0x10..chpe_rva + 0x14].copy_from_slice(&(redir_rva as u32).to_le_bytes());
        img[chpe_rva + 0x34..chpe_rva + 0x38].copy_from_slice(&1u32.to_le_bytes());
        img[redir_rva..redir_rva + 4].copy_from_slice(&export_fn_rva.to_le_bytes());
        img[redir_rva + 4..redir_rva + 8].copy_from_slice(&native_target_rva.to_le_bytes());

        // AuxiliaryIAT 指向模块外（模拟 lld-link icall thunk）时走导出表 + CHPE 重定向。
        assert_eq!(
            resolve_arm64ec_export(
                &img,
                image_base,
                b"KiUserExceptionDispatcher",
                0x1_0000_0000
            ),
            Some(image_base + u64::from(native_target_rva))
        );
        // AuxiliaryIAT 落在导出入口时仍按 CHPE 重定向解析到原生实现。
        assert_eq!(
            resolve_arm64ec_export(
                &img,
                image_base,
                b"KiUserExceptionDispatcher",
                image_base + u64::from(export_fn_rva)
            ),
            Some(image_base + u64::from(native_target_rva))
        );
        // AuxiliaryIAT 已指向未重定向的原生入口时直接保留。
        assert_eq!(
            resolve_arm64ec_export(
                &img,
                image_base,
                b"KiUserExceptionDispatcher",
                image_base + u64::from(native_target_rva)
            ),
            Some(image_base + u64::from(native_target_rva))
        );
        // 不在重定向表中的符号返回导出表原 RVA。
        assert_eq!(
            resolve_arm64ec_export(&img, image_base, b"OtherExport", 0),
            Some(image_base + u64::from(unredir_fn_rva))
        );
    }

    #[test]
    fn wow64_entry_clears_reset_state_flag() {
        let mut cpu = Wow64CpuReserved {
            flags: WOW64_CPURESERVED_FLAG_RESET_STATE | 0x0004,
            machine: 0x014c,
        };
        let ctx = Wow64Context {
            eip: 0x7bc2_b3e0,
            esp: 0x0348_fff0,
            ..Default::default()
        };
        let mut state = Wow64ThreadState::default();
        state.init(0);

        consume_wow64_reset_state(&mut cpu, &ctx, &mut state);
        assert_eq!(cpu.flags & WOW64_CPURESERVED_FLAG_RESET_STATE, 0);
        assert_eq!(cpu.flags & 0x0004, 0x0004);
        assert_eq!(state.registers.pc, 0x7bc2_b3e0);
        assert_eq!(state.registers.gpr[4], 0x0348_fff0);
    }

    #[test]
    fn arm64ec_entry_context_preserves_full_x87_when_fcw_zero() {
        let mut state = Arm64EcThreadState::default();
        state.init(0x7000_1000, 0x7000_2000);
        let prev_status = 0x027f
            | ((3u64 << 11) << 16)
            | (u64::from(abridged_to_full_ftw(0x01)) << 32)
            | (0x0123u64 << 48);
        state.floating_point.status = prev_status;
        state.floating_point.selectors = 0x002b_0033;
        state.floating_point.ip = 0x1400_9999;
        state.floating_point.dp = 0x0019_8888;
        state.floating_point.mxcsr = 0x1f80;
        state.floating_point.values[3][..10].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);

        let mut ctx = ContextAmd64 {
            context_flags: CONTEXT_AMD64_FULL | CONTEXT_AMD64_SEGMENTS,
            mx_csr: 0x9fc0,
            ..Default::default()
        };
        ctx.flt_save.control_word = 0;
        ctx.flt_save.status_word = 0;
        ctx.flt_save.tag_word = 0;
        ctx.flt_save.xmm_registers[0] = [0x42; 16];

        load_arm64ec_entry_context(&ctx, &mut state);
        assert_eq!(state.floating_point.status, prev_status);
        assert_eq!(state.floating_point.selectors, 0x002b_0033);
        assert_eq!(state.floating_point.ip, 0x1400_9999);
        assert_eq!(state.floating_point.dp, 0x0019_8888);
        assert_eq!(
            state.floating_point.values[3][..10],
            [1, 2, 3, 4, 5, 6, 7, 8, 9, 10]
        );
        assert_eq!(state.floating_point.mxcsr, 0x9fc0);
        assert_eq!(state.registers.vectors[0], [0x42; 16]);

        // 非零 FCW 时按正常语义完整载入新 x87 状态。
        let mut live = ContextAmd64 {
            context_flags: CONTEXT_AMD64_FLOATING_POINT,
            mx_csr: 0x1f80,
            ..Default::default()
        };
        live.flt_save.control_word = 0x037f;
        live.flt_save.status_word = 0;
        live.flt_save.tag_word = 0;
        load_arm64ec_entry_context(&live, &mut state);
        assert_eq!(state.floating_point.status as u16, 0x037f);
        assert_eq!(state.floating_point.values[3], [0; 16]);
        assert_eq!(state.floating_point.ip, 0);
        assert_eq!(state.floating_point.mxcsr, 0x1f80);
    }

    #[test]
    fn wow64_paired_suspend_sync_guards_concurrent_resume() {
        // 并发 NtResumeThread 抢先恢复（guard_prev == 0）：跳过 sync 但仍配对 resume。
        let mut synced = false;
        let mut resumed = 0;
        let st = with_paired_suspend(
            || Ok(0),
            || {
                synced = true;
                STATUS_SUCCESS
            },
            || {
                resumed += 1;
                STATUS_SUCCESS
            },
        );
        assert_eq!(st, STATUS_SUCCESS);
        assert!(!synced);
        assert_eq!(resumed, 1);

        // 保持挂起（guard_prev >= 1）：执行 sync 后配对 resume，并透传权限拒绝状态。
        synced = false;
        resumed = 0;
        let st = with_paired_suspend(
            || Ok(1),
            || {
                synced = true;
                STATUS_ACCESS_DENIED
            },
            || {
                resumed += 1;
                STATUS_SUCCESS
            },
        );
        assert_eq!(st, STATUS_ACCESS_DENIED);
        assert!(synced);
        assert_eq!(resumed, 1);

        // 配对挂起本身失败：不执行 sync，也不得误调 resume。
        synced = false;
        resumed = 0;
        let st = with_paired_suspend(
            || Err(STATUS_UNSUCCESSFUL),
            || {
                synced = true;
                STATUS_SUCCESS
            },
            || {
                resumed += 1;
                STATUS_SUCCESS
            },
        );
        assert_eq!(st, STATUS_UNSUCCESSFUL);
        assert!(!synced);
        assert_eq!(resumed, 0);
    }
}
