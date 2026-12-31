//! 同步故障修正表（`source_read_fixup`）与跨 ISA 控制信号中止窗口（`bridge_abort`）。
use super::*;

pub(in crate::runtime) enum AccessFixup {
    Resume(u64),
    CopyFault(u64),
}

/// 同步 SEGV/BUS 的修正去处。批量复制把准确访存地址交还调用方。
pub(in crate::runtime) fn source_read_fixup(pc: u64) -> Option<AccessFixup> {
    unsafe extern "C" {
        fn shim_bridge_call_guarded();
        fn shim_bridge_call_guarded_end();
        fn shim_bridge_call_slow();
        fn shim_bridge_return_guarded();
        fn shim_bridge_return_guarded_end();
        fn shim_bridge_return_slow();
        fn shim_interwork_enter_guarded();
        fn shim_interwork_enter_guarded_end();
        fn shim_interwork_enter_slow();
        fn shim_interwork_leave_guarded();
        fn shim_interwork_leave_guarded_end();
        fn shim_interwork_leave_slow();
        fn shim_interwork_callback_call_guarded();
        fn shim_interwork_callback_call_guarded_end();
        fn shim_interwork_callback_call_slow();
        fn shim_interwork_callback_return_guarded();
        fn shim_interwork_callback_return_guarded_end();
        fn shim_interwork_callback_return_slow();
        fn shim_interwork_enter_packed_guarded();
        fn shim_interwork_enter_packed_guarded_end();
        fn shim_interwork_enter_packed_slow();
        fn shim_native_check_guarded();
        fn shim_native_check_guarded_end();
        fn shim_interwork_native_check_miss();
        fn shim_interwork_leave_native_guarded();
        fn shim_interwork_leave_native_guarded_end();
        fn shim_interwork_leave_native_slow();
        fn shim_native_trampoline_guarded();
        fn shim_native_trampoline_guarded_end();
        fn shim_native_trampoline_fault();
    }
    for (start, end, resume) in [
        (
            shim_bridge_call_guarded as *const () as u64,
            shim_bridge_call_guarded_end as *const () as u64,
            shim_bridge_call_slow as *const () as u64,
        ),
        (
            shim_bridge_return_guarded as *const () as u64,
            shim_bridge_return_guarded_end as *const () as u64,
            shim_bridge_return_slow as *const () as u64,
        ),
        (
            shim_interwork_enter_guarded as *const () as u64,
            shim_interwork_enter_guarded_end as *const () as u64,
            shim_interwork_enter_slow as *const () as u64,
        ),
        (
            shim_interwork_leave_guarded as *const () as u64,
            shim_interwork_leave_guarded_end as *const () as u64,
            shim_interwork_leave_slow as *const () as u64,
        ),
        (
            shim_interwork_callback_call_guarded as *const () as u64,
            shim_interwork_callback_call_guarded_end as *const () as u64,
            shim_interwork_callback_call_slow as *const () as u64,
        ),
        (
            shim_interwork_callback_return_guarded as *const () as u64,
            shim_interwork_callback_return_guarded_end as *const () as u64,
            shim_interwork_callback_return_slow as *const () as u64,
        ),
        (
            shim_interwork_enter_packed_guarded as *const () as u64,
            shim_interwork_enter_packed_guarded_end as *const () as u64,
            shim_interwork_enter_packed_slow as *const () as u64,
        ),
        (
            shim_native_check_guarded as *const () as u64,
            shim_native_check_guarded_end as *const () as u64,
            shim_interwork_native_check_miss as *const () as u64,
        ),
        (
            shim_interwork_leave_native_guarded as *const () as u64,
            shim_interwork_leave_native_guarded_end as *const () as u64,
            shim_interwork_leave_native_slow as *const () as u64,
        ),
        (
            shim_native_trampoline_guarded as *const () as u64,
            shim_native_trampoline_guarded_end as *const () as u64,
            shim_native_trampoline_fault as *const () as u64,
        ),
    ] {
        if (start..end).contains(&pc) {
            return Some(AccessFixup::Resume(resume));
        }
    }
    // 批量复制的装载/存储散布在循环体内，按整个循环区间识别故障。
    for (start, end) in [
        (
            shim_source_copy16 as *const () as u64,
            shim_source_copy1 as *const () as u64,
        ),
        (
            shim_guest_write16 as *const () as u64,
            shim_guest_write1 as *const () as u64,
        ),
        (
            shim_source_load_u32_acquire4 as *const () as u64,
            shim_source_load_u32_acquire4 as *const () as u64,
        ),
        (
            shim_probe_write_u8_guarded as *const () as u64,
            (shim_probe_write_u8_guarded_end as *const () as u64).saturating_sub(4),
        ),
        (
            shim_dc_civac_insn as *const () as u64,
            shim_dc_civac_insn as *const () as u64,
        ),
    ] {
        if (start..=end).contains(&pc) {
            return Some(AccessFixup::CopyFault(shim_copy_fault as *const () as u64));
        }
    }
    [
        shim_source_load16 as *const () as u64,
        shim_source_load8 as *const () as u64,
        shim_source_load4 as *const () as u64,
        shim_source_load1 as *const () as u64,
        shim_source_probe4 as *const () as u64,
    ]
    .contains(&pc)
    .then_some(AccessFixup::Resume(
        shim_source_unreadable as *const () as u64,
    ))
}

/// bridge 提交新 ISA 后、跳入目标前的待处理检查窗口：控制通知在这里改为
/// Fallthrough 离场，现场已完全在新 ISA 的寄存器中。
pub(in crate::runtime) fn bridge_abort(pc: u64) -> Option<u64> {
    unsafe extern "C" {
        fn shim_bridge_call_window();
        fn shim_bridge_call_window_end();
        fn shim_bridge_call_abort();
        fn shim_bridge_return_window();
        fn shim_bridge_return_window_end();
        fn shim_bridge_return_abort();
        fn shim_interwork_enter_window();
        fn shim_interwork_enter_window_end();
        fn shim_interwork_enter_abort();
        fn shim_interwork_leave_window();
        fn shim_interwork_leave_window_end();
        fn shim_interwork_leave_abort();
        fn shim_interwork_callback_call_window();
        fn shim_interwork_callback_call_window_end();
        fn shim_interwork_callback_call_abort();
        fn shim_interwork_callback_return_window();
        fn shim_interwork_callback_return_window_end();
        fn shim_interwork_callback_return_abort();
        fn shim_helper_window();
        fn shim_helper_window_end();
        fn shim_helper_abort();
        fn shim_soft_mmu_window();
        fn shim_soft_mmu_window_end();
        fn shim_soft_mmu_abort();
        fn shim_native_trampoline_window();
        fn shim_native_trampoline_window_end();
        fn shim_native_trampoline_abort();
    }
    [
        (
            shim_bridge_call_window as *const () as u64,
            shim_bridge_call_window_end as *const () as u64,
            shim_bridge_call_abort as *const () as u64,
        ),
        (
            shim_bridge_return_window as *const () as u64,
            shim_bridge_return_window_end as *const () as u64,
            shim_bridge_return_abort as *const () as u64,
        ),
        (
            shim_interwork_enter_window as *const () as u64,
            shim_interwork_enter_window_end as *const () as u64,
            shim_interwork_enter_abort as *const () as u64,
        ),
        (
            shim_interwork_leave_window as *const () as u64,
            shim_interwork_leave_window_end as *const () as u64,
            shim_interwork_leave_abort as *const () as u64,
        ),
        (
            shim_interwork_callback_call_window as *const () as u64,
            shim_interwork_callback_call_window_end as *const () as u64,
            shim_interwork_callback_call_abort as *const () as u64,
        ),
        (
            shim_interwork_callback_return_window as *const () as u64,
            shim_interwork_callback_return_window_end as *const () as u64,
            shim_interwork_callback_return_abort as *const () as u64,
        ),
        (
            shim_helper_window as *const () as u64,
            shim_helper_window_end as *const () as u64,
            shim_helper_abort as *const () as u64,
        ),
        (
            shim_soft_mmu_window as *const () as u64,
            shim_soft_mmu_window_end as *const () as u64,
            shim_soft_mmu_abort as *const () as u64,
        ),
        (
            shim_native_trampoline_window as *const () as u64,
            shim_native_trampoline_window_end as *const () as u64,
            shim_native_trampoline_abort as *const () as u64,
        ),
    ]
    .into_iter()
    .find_map(|(start, end, abort)| (start..end).contains(&pc).then_some(abort))
}

pub(in crate::runtime) fn entry_abortable(pc: u64) -> bool {
    (shim_entry_abortable as *const () as u64..shim_entry_end as *const () as u64).contains(&pc)
}

#[cfg(test)]
pub(in crate::runtime) fn transition_ranges() -> [(&'static str, u64, u64); 2] {
    unsafe extern "C" {
        fn shim_leave();
        fn shim_restore_saved_host_end();
    }
    [
        (
            "enter",
            shim_enter as *const () as u64,
            shim_entry_end as *const () as u64,
        ),
        (
            "leave",
            shim_leave as *const () as u64,
            shim_restore_saved_host_end as *const () as u64,
        ),
    ]
}

#[cfg(test)]
pub(in crate::runtime) fn dit_transition_ranges() -> [(&'static str, u64, u64); 2] {
    unsafe extern "C" {
        fn shim_leave_dit();
        fn shim_asm_end();
    }
    [
        (
            "dit_prefix",
            shim_enter_dit as *const () as u64,
            shim_leave_dit as *const () as u64,
        ),
        (
            "dit_leave",
            shim_leave_dit as *const () as u64,
            shim_asm_end as *const () as u64,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_trampoline_registers_signal_abort_window_and_table() {
        unsafe extern "C" {
            fn shim_helper_window();
            fn shim_helper_window_end();
            fn shim_helper_abort();
        }
        let start = shim_helper_window as *const () as u64;
        let end = shim_helper_window_end as *const () as u64;
        let abort = shim_helper_abort as *const () as u64;
        assert!(end > start);
        for pc in (start..end).step_by(4) {
            assert_eq!(bridge_abort(pc), Some(abort), "pc={pc:#x}");
        }
        assert_eq!(bridge_abort(end), None);
        let [trampoline, table] = helpers();
        assert_ne!(trampoline, 0);
        assert_eq!(table, crate::helpers::HELPER_TABLE.as_ptr() as u64);

        unsafe extern "C" {
            fn shim_native_trampoline_window();
            fn shim_native_trampoline_window_end();
            fn shim_native_trampoline_abort();
            fn shim_native_trampoline_guarded();
            fn shim_native_trampoline_guarded_end();
            fn shim_native_trampoline_fault();
        }
        let w_start = shim_native_trampoline_window as *const () as u64;
        let w_end = shim_native_trampoline_window_end as *const () as u64;
        let w_abort = shim_native_trampoline_abort as *const () as u64;
        assert!(w_end > w_start);
        for pc in (w_start..w_end).step_by(4) {
            assert_eq!(bridge_abort(pc), Some(w_abort), "pc={pc:#x}");
        }
        assert_eq!(bridge_abort(w_end), None);
        let g_start = shim_native_trampoline_guarded as *const () as u64;
        let g_end = shim_native_trampoline_guarded_end as *const () as u64;
        let g_fault = shim_native_trampoline_fault as *const () as u64;
        assert!(g_end > g_start);
        assert!(matches!(
            source_read_fixup(g_start),
            Some(AccessFixup::Resume(target)) if target == g_fault
        ));
    }
}
