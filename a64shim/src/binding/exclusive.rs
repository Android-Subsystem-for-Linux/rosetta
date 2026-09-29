//! 将短的 A64 独占读改写成一个可直接穿过条件分支的缓存块。
//!
//! 独占读与独占写之间不插入访存地址转换或寄存器压栈。未匹配的序列
//! 仍由普通访存转换处理；这里不改变客体的原子操作语义。

use core::{ffi::c_void, ptr, sync::atomic::Ordering};

use super::fault_sites::{self, FaultKind, FaultSite};
use super::{BAD_GUEST_ADDRESS, CallbackState, CodeRange, EntryLabels};
use crate::{cbinding::gum, sys::raw_syscall};

const REGION_INSNS: usize = 4;

pub(super) struct Plan {
    native_pc: u64,
    logical_pc: u64,
    words: [u32; REGION_INSNS],
    exit_native: u64,
    base: u32,
    access_bytes: u64,
    address_reg: u32,
    temporary_reg: u32,
}

fn read_words(native_pc: u64) -> Option<[u32; REGION_INSNS]> {
    if native_pc & 4095 > 4096 - (REGION_INSNS * 4) as u64 {
        return None;
    }
    let mut words = [0u32; REGION_INSNS];
    let local = libc::iovec {
        iov_base: words.as_mut_ptr().cast::<c_void>(),
        iov_len: core::mem::size_of_val(&words),
    };
    let remote = libc::iovec {
        iov_base: native_pc as usize as *mut c_void,
        iov_len: core::mem::size_of_val(&words),
    };
    let pid = raw_syscall(libc::SYS_getpid as u64, [0; 6]);
    let read = raw_syscall(
        libc::SYS_process_vm_readv as u64,
        [
            pid as u64,
            ptr::addr_of!(local) as u64,
            1,
            ptr::addr_of!(remote) as u64,
            1,
            0,
        ],
    );
    (read == core::mem::size_of_val(&words) as i64).then_some(words)
}

fn is_single_load(id: u32) -> bool {
    matches!(
        id,
        gum::arm64_insn_ARM64_INS_LDXR
            | gum::arm64_insn_ARM64_INS_LDAXR
            | gum::arm64_insn_ARM64_INS_LDXRB
            | gum::arm64_insn_ARM64_INS_LDAXRB
            | gum::arm64_insn_ARM64_INS_LDXRH
            | gum::arm64_insn_ARM64_INS_LDAXRH
    )
}

fn is_single_store(word: u32) -> bool {
    matches!(word & 0x3f60_fc00, 0x0800_7c00 | 0x0800_fc00)
}

fn branch_target(pc: u64, word: u32) -> Option<u64> {
    if word & 0xff00_0010 != 0x5400_0000 || word & 15 >= 14 {
        return None;
    }
    let imm19 = i64::from((word >> 5) & 0x7ffff);
    let displacement = (imm19 << 45) >> 43;
    Some(pc.wrapping_add(displacement as u64))
}

pub(super) fn plan(
    state: &CallbackState,
    code: &[CodeRange],
    instruction: &gum::cs_insn,
    word: u32,
) -> Option<Plan> {
    if !is_single_load(instruction.id) || instruction.size != 4 {
        return None;
    }
    let native_pc = instruction.address;
    let words = read_words(native_pc)?;
    if words[0] != word {
        return None;
    }
    for offset in 1..REGION_INSNS {
        if !CallbackState::contains(code, native_pc + (offset * 4) as u64) {
            return None;
        }
    }
    let cmp = words[1];
    if cmp & 0x7fe0_fc1f != 0x6b00_001f || !is_single_store(words[3]) {
        return None;
    }
    let exit_native = branch_target(native_pc + 8, words[2])?;
    if native_pc < exit_native && exit_native <= native_pc + 12
        || !CallbackState::contains(code, exit_native)
    {
        return None;
    }
    let base = (word >> 5) & 31;
    let store = words[3];
    if base == 31
        || (store >> 5) & 31 != base
        || (store >> 30) & 3 != (word >> 30) & 3
        || (word >> 21) & 1 != 0
    {
        return None;
    }
    let used = (1u32 << base)
        | (1u32 << (word & 31))
        | (1u32 << (store & 31))
        | (1u32 << ((store >> 16) & 31))
        | (1u32 << ((cmp >> 5) & 31))
        | (1u32 << ((cmp >> 16) & 31));
    let mut free = [15u32, 14, 13, 12, 11, 10, 9, 8, 7, 6, 16, 17]
        .into_iter()
        .filter(|index| used & (1u32 << index) == 0);
    let address_reg = free.next()?;
    let temporary_reg = free.next()?;
    let logical_base = state.code_logical_base.load(Ordering::Acquire);
    let native_base = state.code_native_base.load(Ordering::Acquire);
    let size = state.code_mapping_size.load(Ordering::Acquire);
    let access_bytes = 1u64 << ((word >> 30) & 3);
    if native_base == 0 || size < access_bytes {
        return None;
    }
    Some(Plan {
        native_pc,
        logical_pc: logical_base + (native_pc - native_base),
        words,
        exit_native,
        base,
        access_bytes,
        address_reg,
        temporary_reg,
    })
}

fn register(index: u32) -> gum::arm64_reg {
    gum::arm64_reg_ARM64_REG_X0 + index
}

unsafe fn next_expected(iterator: *mut gum::GumStalkerIterator, pc: u64, word: u32) -> bool {
    let mut next = ptr::null();
    if unsafe { gum::gum_stalker_iterator_next(iterator, &mut next) } == 0 || next.is_null() {
        return false;
    }
    let next = unsafe { &*next };
    next.address == pc
        && next.size == 4
        && u32::from_le_bytes(next.bytes[..4].try_into().unwrap()) == word
}

unsafe fn unsupported(writer: *mut gum::GumArm64Writer, source_pc: u64) {
    unsafe {
        fault_sites::record(
            (*writer).pc,
            FaultSite {
                source_pc,
                kind: FaultKind::Unsupported,
            },
        );
        gum::gum_arm64_writer_put_brk_imm(writer, crate::consts::BRK_TAG_UNSUPPORTED);
    }
}

/// 返回完整读写区域的最后一条客体指令之后的地址。
pub(super) unsafe fn emit(
    iterator: *mut gum::GumStalkerIterator,
    writer: *mut gum::GumArm64Writer,
    state: &CallbackState,
    plan: &Plan,
) -> u64 {
    let address = register(plan.address_reg);
    let temporary = register(plan.temporary_reg);
    let base = register(plan.base);
    let xzr = gum::arm64_reg_ARM64_REG_XZR;
    let sp = gum::arm64_reg_ARM64_REG_SP;
    let logical_base = state.code_logical_base.load(Ordering::Acquire);
    let native_base = state.code_native_base.load(Ordering::Acquire);
    let size = state.code_mapping_size.load(Ordering::Acquire);
    let maximum = logical_base + size - plan.access_bytes;
    let labels = Box::new(EntryLabels {
        skip: 0,
        done: 0,
        after: 0,
    });
    let invalid = ptr::addr_of!(labels.skip).cast::<c_void>();
    let valid = ptr::addr_of!(labels.done).cast::<c_void>();
    let continue_at = ptr::addr_of!(labels.after).cast::<c_void>();
    state
        .entry_labels
        .lock()
        .expect("独占区域标签表损坏")
        .push(labels);

    unsafe {
        assert_ne!(
            gum::gum_arm64_writer_put_push_reg_reg(writer, temporary, address),
            0
        );
        gum::gum_arm64_writer_put_mov_reg_nzcv(writer, temporary);
        assert_ne!(
            gum::gum_arm64_writer_put_push_reg_reg(writer, temporary, xzr),
            0
        );
        assert_ne!(
            gum::gum_arm64_writer_put_mov_reg_reg(writer, address, base),
            0
        );
        assert_ne!(
            gum::gum_arm64_writer_put_and_reg_reg_imm(
                writer,
                address,
                address,
                0x00ff_ffff_ffff_ffff,
            ),
            0
        );
        assert_ne!(
            gum::gum_arm64_writer_put_ldr_reg_u64(writer, temporary, logical_base),
            0
        );
        assert_ne!(
            gum::gum_arm64_writer_put_cmp_reg_reg(writer, address, temporary),
            0
        );
        gum::gum_arm64_writer_put_b_cond_label(writer, gum::arm64_cc_ARM64_CC_LO, invalid);
        assert_ne!(
            gum::gum_arm64_writer_put_ldr_reg_u64(writer, temporary, maximum),
            0
        );
        assert_ne!(
            gum::gum_arm64_writer_put_cmp_reg_reg(writer, address, temporary),
            0
        );
        gum::gum_arm64_writer_put_b_cond_label(writer, gum::arm64_cc_ARM64_CC_LS, valid);
        assert_ne!(gum::gum_arm64_writer_put_label(writer, invalid), 0);
        let bad_address = BAD_GUEST_ADDRESS.with(|slot| slot.as_ptr() as u64);
        assert_ne!(
            gum::gum_arm64_writer_put_ldr_reg_u64(writer, address, bad_address),
            0
        );
        assert_ne!(
            gum::gum_arm64_writer_put_str_reg_reg_offset(writer, base, address, 0),
            0
        );
        assert_ne!(
            gum::gum_arm64_writer_put_pop_reg_reg(writer, temporary, xzr),
            0
        );
        gum::gum_arm64_writer_put_mov_nzcv_reg(writer, temporary);
        assert_ne!(
            gum::gum_arm64_writer_put_pop_reg_reg(writer, temporary, address),
            0
        );
        fault_sites::record(
            (*writer).pc,
            FaultSite {
                source_pc: plan.logical_pc,
                kind: FaultKind::Bounds { write: false },
            },
        );
        gum::gum_arm64_writer_put_brk_imm(writer, crate::consts::BRK_TAG_BOUNDS);
        assert_ne!(gum::gum_arm64_writer_put_label(writer, valid), 0);
        assert_ne!(
            gum::gum_arm64_writer_put_pop_reg_reg(writer, temporary, xzr),
            0
        );
        gum::gum_arm64_writer_put_mov_nzcv_reg(writer, temporary);
        assert_ne!(
            gum::gum_arm64_writer_put_ldr_reg_reg_offset(writer, temporary, sp, 0),
            0
        );
        assert_ne!(
            gum::gum_arm64_writer_put_ldr_reg_u64(
                writer,
                address,
                native_base.wrapping_sub(logical_base)
            ),
            0
        );
        assert_ne!(
            gum::gum_arm64_writer_put_add_reg_reg_reg(writer, address, base, address),
            0
        );
        fault_sites::record(
            (*writer).pc,
            FaultSite {
                source_pc: plan.logical_pc,
                kind: FaultKind::Memory {
                    scratch_a: plan.temporary_reg as usize,
                    scratch_b: plan.address_reg as usize,
                    scratch_c: 31,
                    access_bytes: plan.access_bytes,
                    write: false,
                },
            },
        );
        gum::gum_arm64_writer_put_instruction(
            writer,
            (plan.words[0] & !(31 << 5)) | (plan.address_reg << 5),
        );
    }

    if !unsafe { next_expected(iterator, plan.native_pc + 4, plan.words[1]) } {
        unsafe {
            assert_ne!(
                gum::gum_arm64_writer_put_pop_reg_reg(writer, temporary, address),
                0
            );
            unsupported(writer, plan.logical_pc + 4);
        }
        return plan.native_pc + 4;
    }
    unsafe { gum::gum_arm64_writer_put_instruction(writer, plan.words[1]) };

    if !unsafe { next_expected(iterator, plan.native_pc + 8, plan.words[2]) } {
        unsafe {
            assert_ne!(
                gum::gum_arm64_writer_put_pop_reg_reg(writer, temporary, address),
                0
            );
            unsupported(writer, plan.logical_pc + 8);
        }
        return plan.native_pc + 8;
    }
    let inverse: gum::arm64_cc = ((plan.words[2] & 15) ^ 1) + 1;
    unsafe {
        gum::gum_arm64_writer_put_b_cond_label(writer, inverse, continue_at);
        assert_ne!(
            gum::gum_arm64_writer_put_pop_reg_reg(writer, temporary, address),
            0
        );
        gum::gum_stalker_iterator_put_branch_to_address(
            iterator,
            plan.exit_native as usize as *const c_void,
        );
        assert_ne!(gum::gum_arm64_writer_put_label(writer, continue_at), 0);
    }

    if !unsafe { next_expected(iterator, plan.native_pc + 12, plan.words[3]) } {
        unsafe {
            assert_ne!(
                gum::gum_arm64_writer_put_pop_reg_reg(writer, temporary, address),
                0
            );
            unsupported(writer, plan.logical_pc + 12);
        }
        return plan.native_pc + 12;
    }
    unsafe {
        fault_sites::record(
            (*writer).pc,
            FaultSite {
                source_pc: plan.logical_pc + 12,
                kind: FaultKind::Memory {
                    scratch_a: plan.temporary_reg as usize,
                    scratch_b: plan.address_reg as usize,
                    scratch_c: 31,
                    access_bytes: plan.access_bytes,
                    write: true,
                },
            },
        );
        gum::gum_arm64_writer_put_instruction(
            writer,
            (plan.words[3] & !(31 << 5)) | (plan.address_reg << 5),
        );
        assert_ne!(
            gum::gum_arm64_writer_put_pop_reg_reg(writer, temporary, address),
            0
        );
    }
    plan.native_pc + 16
}
