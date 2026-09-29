//! Stalker 变换回调：逐块分发 syscall/TLS/访存改写与故障点登记。

use core::ffi::c_void;
use std::{
    cell::{Cell, RefCell},
    sync::{Arc, RwLockReadGuard, atomic::Ordering},
};

use super::{
    CallbackState, CompiledBlock, ENTRY_SOURCE, GUEST_TLS, current_tid, exclusive, fault_sites,
    memory,
};
#[cfg(feature = "probe")]
use super::EXIT_STACK;
use crate::cbinding::gum;

mod callouts;
mod emit;
pub(super) mod entry;

use callouts::{destroy_site, destroy_tls_write_site, on_syscall, write_guest_tls};
#[cfg(feature = "probe")]
use callouts::{destroy_restore_site, interrupt_probe_hit, restore_x17};
use emit::{emit_safe_point, emit_switch_tail};
use entry::emit_conditional_entry;

thread_local! {
    static ACTIVE_TRANSFORMS: RefCell<Vec<*const CallbackState>> = const { RefCell::new(Vec::new()) };
}

pub(super) struct TransformReadGuard<'a> {
    state: *const CallbackState,
    _guard: Option<RwLockReadGuard<'a, ()>>,
}

impl<'a> TransformReadGuard<'a> {
    fn new(state: &'a CallbackState) -> Self {
        let pointer = state as *const CallbackState;
        let nested = ACTIVE_TRANSFORMS.with(|active| active.borrow().contains(&pointer));
        let guard = (!nested).then(|| {
            state
                .transform_gate
                .read()
                .expect("guest transform gate poisoned")
        });
        ACTIVE_TRANSFORMS.with(|active| active.borrow_mut().push(pointer));
        Self {
            state: pointer,
            _guard: guard,
        }
    }
}

impl Drop for TransformReadGuard<'_> {
    fn drop(&mut self) {
        ACTIVE_TRANSFORMS.with(|active| {
            assert_eq!(active.borrow_mut().pop(), Some(self.state));
        });
    }
}

struct SyscallSite {
    state: *const CallbackState,
    source_pc: u64,
}

#[cfg(feature = "probe")]
struct RestoreSite {
    source_pc: u64,
}

struct TlsWriteSite {
    source_register: u32,
}

const MASK_TPIDR: u32 = 0xffff_ffe0;
const MRS_TPIDR_EL0: u32 = 0xd53b_d040;
const MSR_TPIDR_EL0: u32 = 0xd51b_d040;
const MRS_TPIDRRO_EL0: u32 = 0xd53b_d060;
const ARM64_NOP: u32 = 0xd503_201f;

fn gum_register(index: u32) -> gum::arm64_reg {
    match index {
        0..=28 => gum::arm64_reg_ARM64_REG_X0 + index,
        29 => gum::arm64_reg_ARM64_REG_FP,
        30 => gum::arm64_reg_ARM64_REG_LR,
        _ => unreachable!("A64 XZR has no Gum register"),
    }
}

#[allow(unused_variables, unused_assignments)] // `first` is consumed only by device probes.
pub(super) unsafe extern "C" fn transform(
    iterator: *mut gum::GumStalkerIterator,
    output: *mut gum::GumStalkerOutput,
    data: *mut c_void,
) {
    let state = unsafe { &*data.cast::<CallbackState>() };
    #[cfg(feature = "probe")]
    let body_pc = CallbackState::initial_body_pc(output);
    let _transform_gate = TransformReadGuard::new(state);
    let code = {
        let snapshot = state.code.read().expect("guest code registry poisoned");
        Arc::clone(&snapshot)
    };
    let guest_lo = state.guest_lo.load(Ordering::Acquire);
    let guest_hi = state.guest_hi.load(Ordering::Acquire);
    let mut insn: *const gum::cs_insn = core::ptr::null();
    let mut first = true;
    let mut block_start = None;
    let mut block_end = 0;
    let mut previous_guest_domain = false;
    let mut entry_capable = false;
    // 块内访存 run 摊销状态;块翻译结束(或任何非 run 路径)前必须 flush。
    let mut run = memory::RunState::default();
    loop {
        if previous_guest_domain && (block_end & 4095) == 0 && block_end <= guest_hi {
            // Gum 会在 iterator_next() 里读下一条源指令。先结束当前页，
            // 让冷路径校验下一页，再交给解码器。
            unsafe {
                gum::gum_stalker_iterator_set_continuation(iterator, block_end as *const c_void)
            };
            break;
        }
        if unsafe { gum::gum_stalker_iterator_next(iterator, &mut insn) } == 0 {
            break;
        }
        // AArch64 SVC: fixed bits 0xd4000001, immediate in bits 5..20.
        let instruction = unsafe { &*insn };
        let word = u32::from_le_bytes(instruction.bytes[..4].try_into().expect("A64 instruction"));
        let guest = CallbackState::contains(&code, instruction.address);
        previous_guest_domain = guest_lo <= instruction.address && instruction.address < guest_hi;
        if block_start.is_none() {
            block_start = Some(instruction.address);
        }
        block_end = instruction.address + u64::from(instruction.size);
        if first && guest && ENTRY_SOURCE.with(Cell::get) == instruction.address {
            unsafe { emit_conditional_entry((*output).writer.arm64, state) };
            entry_capable = true;
        }
        if first && guest && state.safe_point_handler.get().is_some() {
            unsafe { emit_safe_point(iterator, (*output).writer.arm64, state) };
        }
        #[cfg(feature = "probe")]
        if first && guest {
            let site = Box::new(RestoreSite {
                source_pc: instruction.address,
            });
            unsafe {
                gum::gum_stalker_iterator_put_callout(
                    iterator,
                    Some(restore_x17),
                    Box::into_raw(site).cast(),
                    Some(destroy_restore_site),
                )
            };
        }
        #[cfg(feature = "probe")]
        if first && guest && state.interrupt_probe.load(Ordering::Acquire) {
            unsafe {
                gum::gum_stalker_iterator_put_callout(
                    iterator,
                    Some(interrupt_probe_hit),
                    core::ptr::null_mut(),
                    None,
                )
            };
        }
        first = false;
        if guest {
            if let Some(plan) = exclusive::plan(state, &code, instruction, word) {
                run.flush(unsafe { (*output).writer.arm64 });
                let end =
                    unsafe { exclusive::emit(iterator, (*output).writer.arm64, state, &plan) };
                block_end = end;
                if end != instruction.address + 16 {
                    break;
                }
                continue;
            }
        }
        if guest && instruction.size == 4 && (word & !0x001f_ffe0) == 0xd400_0001 {
            run.flush(unsafe { (*output).writer.arm64 });
            let site = Box::new(SyscallSite {
                state: data.cast::<CallbackState>(),
                source_pc: instruction.address,
            });
            let site = Box::into_raw(site);
            unsafe {
                gum::gum_stalker_iterator_put_callout(
                    iterator,
                    Some(on_syscall),
                    site.cast(),
                    Some(destroy_site),
                );
                emit_switch_tail((*output).writer.arm64, state, site.cast());
            }
            #[cfg(feature = "probe")]
            let target = state.exit_target.load(Ordering::Acquire);
            #[cfg(feature = "probe")]
            if target != 0 {
                // SAFETY: output is Gum's arm64 writer for this transformer callback.
                let writer = unsafe { (*output).writer.arm64 };
                let stack_top = EXIT_STACK.with(Cell::get);
                if stack_top != 0 {
                    let written = unsafe {
                        gum::gum_arm64_writer_put_ldr_reg_u64(
                            writer,
                            gum::arm64_reg_ARM64_REG_X19,
                            stack_top,
                        )
                    };
                    assert_ne!(written, 0, "Gum 未能写入 worker 原生栈地址");
                }
                unsafe { gum::gum_arm64_writer_put_branch_address(writer, target) };
            }
        } else if guest
            && ((word & MASK_TPIDR) == MRS_TPIDR_EL0 || (word & MASK_TPIDR) == MRS_TPIDRRO_EL0)
        {
            run.flush(unsafe { (*output).writer.arm64 });
            let target = word & 31;
            let writer = unsafe { (*output).writer.arm64 };
            if target == 31 {
                unsafe { gum::gum_arm64_writer_put_instruction(writer, ARM64_NOP) };
            } else {
                let reg = gum_register(target);
                let address = GUEST_TLS.with(|slot| slot.as_ptr() as u64);
                assert_ne!(
                    unsafe { gum::gum_arm64_writer_put_ldr_reg_u64(writer, reg, address) },
                    0
                );
                // The source is this native thread's bionic TLS cell; both
                // instructions write only the guest destination register.
                assert_ne!(
                    unsafe { gum::gum_arm64_writer_put_ldr_reg_reg_offset(writer, reg, reg, 0) },
                    0
                );
            }
        } else if guest && (word & MASK_TPIDR) == MSR_TPIDR_EL0 {
            run.flush(unsafe { (*output).writer.arm64 });
            let site = Box::new(TlsWriteSite {
                source_register: word & 31,
            });
            unsafe {
                gum::gum_stalker_iterator_put_callout(
                    iterator,
                    Some(write_guest_tls),
                    Box::into_raw(site).cast(),
                    Some(destroy_tls_write_site),
                )
            };
        } else if guest
            && (instruction.id == gum::arm64_insn_ARM64_INS_HLT
                || instruction.id == gum::arm64_insn_ARM64_INS_INVALID
                || word == 0)
        {
            let writer = unsafe { (*output).writer.arm64 };
            run.flush(writer);
            let source_pc = state.code_logical_base.load(Ordering::Acquire)
                + (instruction.address - state.code_native_base.load(Ordering::Acquire));
            fault_sites::record(
                unsafe { (*writer).pc },
                fault_sites::FaultSite {
                    source_pc,
                    kind: fault_sites::FaultKind::Unsupported,
                },
            );
            unsafe { gum::gum_arm64_writer_put_brk_imm(writer, crate::consts::BRK_TAG_UNSUPPORTED) };
        } else if guest
            && unsafe {
                memory::rewrite((*output).writer.arm64, state, instruction, word, &mut run)
            }
        {
        } else if !guest && guest_lo <= instruction.address && instruction.address < guest_hi {
            // Guest code outside the executable registry faults at its logical PC.
            let writer = unsafe { (*output).writer.arm64 };
            run.flush(writer);
            let source_pc = state.code_logical_base.load(Ordering::Acquire)
                + (instruction.address - state.code_native_base.load(Ordering::Acquire));
            fault_sites::record(
                unsafe { (*writer).pc },
                fault_sites::FaultSite {
                    source_pc,
                    kind: fault_sites::FaultKind::Code,
                },
            );
            unsafe { gum::gum_arm64_writer_put_brk_imm(writer, crate::consts::BRK_TAG_BOUNDS) };
        } else {
            // 原样保留的指令:run 激活时只允许白名单穿过,其余先 flush。
            if run.is_active() && !memory::verbatim_run_safe(word, run.base()) {
                run.flush(unsafe { (*output).writer.arm64 });
            }
            unsafe { gum::gum_stalker_iterator_keep(iterator) };
        }
    }
    run.flush(unsafe { (*output).writer.arm64 });
    if let Some(start) = block_start {
        if CallbackState::contains(&code, start) {
            state.record_guest_transform();
            state
                .compiled
                .lock()
                .expect("guest block registry poisoned")
                .entry(current_tid())
                .or_default()
                .insert(
                    start,
                    CompiledBlock {
                        end: block_end,
                        #[cfg(feature = "probe")]
                        body: body_pc,
                        valid: true,
                        entry_capable,
                    },
                );
        }
    }
}
