//! 块内访存 run 摊销
//!
//! run 激活期间,x16 钉住 native_base + mask(客体基址)(宿主可执行地址),
//! x17 钉住 mask(客体基址)(逻辑地址,TBI 顶字节已清);客体 x16/x17 的原值
//! 按 stp x16,x17,[sp,#-16]! 保存在原生栈顶,即故障恢复约定的 [sp]/[sp+8]。
//!
//! run 成员的访存指令只改基址字段为 x16 原样发出(1 条);只有越出已验证
//! 区间时才补一次扩展检查。已验证区间以钉住基址的静态偏移记账
//! [floor_rel, ceiling_rel):成员访存完全落在区间内就免检查。
//!
//! 生命周期铁律(破坏任意一条都会向客体泄漏钉住值):
//! - 任何"全量翻译"(emit_memory_plan 等)不得在 run 激活时发出:它会把
//!   钉住值当作客体值保存进自己的故障帧。先 flush。
//! - 任何读写 x16/x17/基址寄存器的指令、写逻辑 SP 槽的指令、callout、
//!   块结束之前,必须先 flush。
//! - run 期间只允许 verbatim_run_safe 白名单内的指令原样穿过。
//! - run 内故障点:访存指令本身的元数据记 Memory{16,17}(恢复自栈顶);
//!   越界慢路径在 brk 前先把所有寄存器恢复干净(Bounds 约定)。
//!
//! 已知语义边界:钉住基址做 mask(B)+off,而硬件语义是 mask(B+off);
//! 仅在 B 低 56 位距 2^56 不足一个偏移量(即地址部分本身 ≥2^56-32K,早已
//! 越出客体窗口)时才可能分叉为误报 SIGSEGV,不会产生错误访存。

use core::{ffi::c_void, ptr, sync::atomic::Ordering};

use super::decode::{MemoryPlan, gpr_register};
use super::emit::emit_memory_plan;
use crate::binding::fault_sites::{self, FaultKind, FaultSite};
use crate::binding::{BAD_GUEST_ADDRESS, CallbackState, EntryLabels, LOGICAL_SP};
use crate::cbinding::gum;

const TBI_MASK: u64 = 0x00ff_ffff_ffff_ffff;

#[derive(Default)]
pub struct RunState {
    active: bool,
    base_is_sp: bool,
    rn: u32,
    floor_rel: i64,
    ceiling_rel: i64,
}

impl RunState {
    pub fn flush(&mut self, writer: *mut gum::GumArm64Writer) {
        if self.active {
            assert_ne!(
                unsafe {
                    gum::gum_arm64_writer_put_pop_reg_reg(
                        writer,
                        gum::arm64_reg_ARM64_REG_X16,
                        gum::arm64_reg_ARM64_REG_X17,
                    )
                },
                0
            );
            self.active = false;
        }
    }

    fn matches(&self, plan: &MemoryPlan) -> bool {
        self.active && self.rn == plan.rn && self.base_is_sp == plan.base_is_sp
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    /// 白名单检查用的基址寄存器号。注意 MemoryPlan.base_is_sp 是寻址模式
    /// 属性(rn==31 时解释为 SP),不是"本次访问用了 sp";真正的 sp 基址
    /// 仅当 rn==31 && base_is_sp。sp 基址的 run 没有会被白名单指令写到的
    /// 真实寄存器(sp 改写只经 rewrite 路径,那里总是先 flush),用不存在
    /// 的寄存器号表示。
    pub fn base(&self) -> u32 {
        if self.rn == 31 && self.base_is_sp {
            u32::MAX
        } else {
            self.rn
        }
    }
}

/// run 资格:无寄存器偏移、无对齐操作、不占用 x16/x17、偏移量能用
/// 单条 add/sub 立即数覆盖的访存;写回形式只允许立即数写回且基址为
/// 普通寄存器。窗口必须是 [0, 2^k)。
fn run_eligible(state: &CallbackState, plan: &MemoryPlan) -> bool {
    if plan.register_offset.is_some()
        || plan.writeback_register.is_some()
        || plan.align_mask.is_some()
        || plan.used_gprs & ((1 << 16) | (1 << 17)) != 0
    {
        return false;
    }
    // 写回形式:只允许立即数写回且基址是普通寄存器(sp 写回要走逻辑槽,
    // 多步操作不划算;写回量必须落在立即数范围)。
    if let Some(disp) = plan.writeback_offset {
        if plan.rn == 31 || !(-4095..=4095).contains(&disp) {
            return false;
        }
    }
    if state.code_logical_base.load(Ordering::Acquire) != 0 {
        return false;
    }
    let size = state.code_mapping_size.load(Ordering::Acquire);
    if !size.is_power_of_two() {
        return false;
    }
    // 检查算术要求 off 与 off+bytes-1 都能用一条 add/sub 立即数表达。
    let last = plan.access_offset + plan.access_bytes as i64 - 1;
    (-4095..=4095).contains(&plan.access_offset) && (-4095..=4095).contains(&last)
}

/// 立即数加减(带符号,|v| ≤ 4095)。
unsafe fn emit_add_signed(writer: *mut gum::GumArm64Writer, reg: u32, value: i64) {

    unsafe {        let gum_reg = gum::arm64_reg_ARM64_REG_X0 + reg;
        if value >= 0 {
            assert_ne!(
                gum::gum_arm64_writer_put_add_reg_reg_imm(writer, gum_reg, gum_reg, value as u64),
                0
            );
        } else {
            assert_ne!(
                gum::gum_arm64_writer_put_sub_reg_reg_imm(writer, gum_reg, gum_reg, (-value) as u64),
                0
            );
        }

    }
}

/// 越界慢路径:把出界的客体地址记入 BAD_GUEST_ADDRESS 槽,恢复所有
/// 寄存器后 brk,并登记 Bounds 故障点。
///
/// # Safety
/// 与 emit_memory_plan 相同;调用时栈布局必须是 [x16 客体值, x17 客体值],
/// scratch_saved 指示栈上是否还压着一个 x15 保存帧。
unsafe fn emit_run_bounds_slow(
    writer: *mut gum::GumArm64Writer,
    offset: i64,
    scratch_saved: bool,
    label: *const c_void,
    source_pc: u64,
    write: bool,
) {

    unsafe {        let x15 = gum::arm64_reg_ARM64_REG_X15;
        let x16 = gum::arm64_reg_ARM64_REG_X16;
        let x17 = gum::arm64_reg_ARM64_REG_X17;
        let xzr = gum::arm64_reg_ARM64_REG_XZR;
        assert_ne!(gum::gum_arm64_writer_put_label(writer, label), 0);
        // 出界客体地址 = mask(x17 + off);此时钉住寄存器可以牺牲。
        assert_ne!(gum::gum_arm64_writer_put_mov_reg_reg(writer, x15, x17), 0);
        if offset != 0 {
            emit_add_signed(writer, 15, offset);
        }
        assert_ne!(
            gum::gum_arm64_writer_put_and_reg_reg_imm(writer, x15, x15, TBI_MASK),
            0
        );
        let bad_address = BAD_GUEST_ADDRESS.with(|slot| slot.as_ptr() as u64);
        assert_ne!(gum::gum_arm64_writer_put_ldr_reg_u64(writer, x16, bad_address), 0);
        assert_ne!(gum::gum_arm64_writer_put_str_reg_reg_offset(writer, x15, x16, 0), 0);
        if scratch_saved {
            assert_ne!(gum::gum_arm64_writer_put_pop_reg_reg(writer, x15, xzr), 0);
        }
        assert_ne!(gum::gum_arm64_writer_put_pop_reg_reg(writer, x16, x17), 0);
        fault_sites::record(
            (*writer).pc,
            FaultSite {
                source_pc,
                kind: FaultKind::Bounds { write },
            },
        );
        gum::gum_arm64_writer_put_brk_imm(writer, 0x436);

    }
}

/// run 建立:与全量路径等价的完整检查,结束后 x16/x17 保持钉住。
unsafe fn emit_run_start(
    writer: *mut gum::GumArm64Writer,
    state: &CallbackState,
    plan: &MemoryPlan,
    source_pc: u64,
    run: &mut RunState,
) {

    unsafe {        let size = state.code_mapping_size.load(Ordering::Acquire);
        let shift = size.trailing_zeros();
        let native_base = state.code_native_base.load(Ordering::Acquire);
        let off = plan.access_offset;
        let bytes = plan.access_bytes;
        let x15 = gum::arm64_reg_ARM64_REG_X15;
        let x16 = gum::arm64_reg_ARM64_REG_X16;
        let x17 = gum::arm64_reg_ARM64_REG_X17;
        let xzr = gum::arm64_reg_ARM64_REG_XZR;
        let labels = Box::new(EntryLabels {
            skip: 0,
            done: 0,
            after: 0,
        });
        let slow = ptr::addr_of!(labels.skip).cast::<c_void>();
        let valid = ptr::addr_of!(labels.done).cast::<c_void>();
        state
            .entry_labels
            .lock()
            .expect("访存标签表损坏")
            .push(labels);
        gum::gum_arm64_writer_put_push_reg_reg(writer, x16, x17);
        // x17 = mask(客体基址)
        if plan.rn == 31 && plan.base_is_sp {
            let sp = LOGICAL_SP.with(|slot| slot.as_ptr() as u64);
            assert_ne!(gum::gum_arm64_writer_put_ldr_reg_u64(writer, x17, sp), 0);
            assert_ne!(gum::gum_arm64_writer_put_ldr_reg_reg_offset(writer, x17, x17, 0), 0);
        } else if plan.rn == 31 {
            assert_ne!(gum::gum_arm64_writer_put_mov_reg_reg(writer, x17, xzr), 0);
        } else {
            assert_ne!(
                gum::gum_arm64_writer_put_mov_reg_reg(writer, x17, gpr_register(plan.rn)),
                0
            );
        }
        assert_ne!(
            gum::gum_arm64_writer_put_and_reg_reg_imm(writer, x17, x17, TBI_MASK),
            0
        );
        // x16 = mask(B + off)(有效客体地址;先加偏移再掩码,与全量路径一致)
        if off != 0 {
            assert_ne!(gum::gum_arm64_writer_put_mov_reg_reg(writer, x16, x17), 0);
            emit_add_signed(writer, 16, off);
            assert_ne!(
                gum::gum_arm64_writer_put_and_reg_reg_imm(writer, x16, x16, TBI_MASK),
                0
            );
        } else {
            assert_ne!(gum::gum_arm64_writer_put_mov_reg_reg(writer, x16, x17), 0);
        }
        // 边界检查:(x16 + bytes - 1) >> shift == 0;scratch 用 x15 保存。
        gum::gum_arm64_writer_put_push_reg_reg(writer, x15, xzr);
        if bytes > 1 {
            assert_ne!(
                gum::gum_arm64_writer_put_add_reg_reg_imm(writer, x15, x16, bytes - 1),
                0
            );
            gum::gum_arm64_writer_put_instruction(
                writer,
                0xd340_fc00 | (shift << 16) | (15 << 5) | 15,
            );
        } else {
            gum::gum_arm64_writer_put_instruction(
                writer,
                0xd340_fc00 | (shift << 16) | (16 << 5) | 15,
            );
        }
        gum::gum_arm64_writer_put_cbz_reg_label(writer, x15, valid);
        emit_run_bounds_slow(writer, off, true, slow, source_pc, plan.write);
        assert_ne!(gum::gum_arm64_writer_put_label(writer, valid), 0);
        // x16 = 宿主地址
        assert_ne!(
            gum::gum_arm64_writer_put_ldr_reg_u64(writer, x15, native_base),
            0
        );
        assert_ne!(gum::gum_arm64_writer_put_add_reg_reg_reg(writer, x16, x16, x15), 0);
        gum::gum_arm64_writer_put_pop_reg_reg(writer, x15, xzr);
        // 访存本体:基址换成 x16,偏移已由 x16 吸收(用归零偏移的计划字)。
        fault_sites::record(
            (*writer).pc,
            FaultSite {
                source_pc,
                kind: FaultKind::Memory {
                    scratch_a: 16,
                    scratch_b: 17,
                    scratch_c: 31,
                    access_bytes: bytes,
                    write: plan.write,
                },
            },
        );
        gum::gum_arm64_writer_put_instruction(writer, (plan.word & !(31 << 5)) | (16 << 5));
        // 钉住点跟随写回后的客体基址。
        let mut base_disp = 0i64;
        if let Some(disp) = plan.writeback_offset {
            // 访存已成功才执行到这里:客体基址寄存器 += disp。
            // 前索引的有效地址本就是新基址(off == disp),钉住地址免调;
            // 后索引要把钉住地址前移 disp。
            emit_add_signed(writer, plan.rn, disp);
            if plan.post_index {
                emit_add_signed(writer, 16, disp);
            }
            emit_add_signed(writer, 17, disp);
            base_disp = -disp;
        } else if off != 0 {
            // 钉住基址本身:x16 = 宿主(B) = 宿主(有效地址) - off。
            emit_add_signed(writer, 16, -off);
        }
        run.active = true;
        run.base_is_sp = plan.base_is_sp;
        run.rn = plan.rn;
        run.floor_rel = off + base_disp;
        run.ceiling_rel = off + bytes as i64 + base_disp;

    }
}

/// run 成员访存:区间内 1 条;区间外先扩展检查。
/// 写回成员在访存成功后依次更新客体基址寄存器与两个钉住值。
unsafe fn emit_run_member(
    writer: *mut gum::GumArm64Writer,
    state: &CallbackState,
    plan: &MemoryPlan,
    source_pc: u64,
    run: &mut RunState,
) {

    unsafe {        let off = plan.access_offset;
        let bytes = plan.access_bytes as i64;
        let covered = off >= run.floor_rel && off + bytes <= run.ceiling_rel;
        if !covered {
            let size = state.code_mapping_size.load(Ordering::Acquire);
            let shift = size.trailing_zeros();
            let x15 = gum::arm64_reg_ARM64_REG_X15;
            let xzr = gum::arm64_reg_ARM64_REG_XZR;
            let labels = Box::new(EntryLabels {
                skip: 0,
                done: 0,
                after: 0,
            });
            let slow = ptr::addr_of!(labels.skip).cast::<c_void>();
            let valid = ptr::addr_of!(labels.done).cast::<c_void>();
            state
                .entry_labels
                .lock()
                .expect("访存标签表损坏")
                .push(labels);
            gum::gum_arm64_writer_put_push_reg_reg(writer, x15, xzr);
            // x15 = mask(B) + off + bytes - 1(钉住值不跨越 2^56,免掩码)
            assert_ne!(
                gum::gum_arm64_writer_put_mov_reg_reg(writer, x15, gum::arm64_reg_ARM64_REG_X17),
                0
            );
            emit_add_signed(writer, 15, off + bytes - 1);
            gum::gum_arm64_writer_put_instruction(writer, 0xd340_fc00 | (shift << 16) | (15 << 5) | 15);
            gum::gum_arm64_writer_put_cbz_reg_label(writer, x15, valid);
            emit_run_bounds_slow(writer, off, true, slow, source_pc, plan.write);
            assert_ne!(gum::gum_arm64_writer_put_label(writer, valid), 0);
            gum::gum_arm64_writer_put_pop_reg_reg(writer, x15, xzr);
            // 区间记账:相接则合并,相离则重置(绝不让空洞混入已验证区间)。
            if off <= run.ceiling_rel && off + bytes >= run.floor_rel {
                run.floor_rel = run.floor_rel.min(off);
                run.ceiling_rel = run.ceiling_rel.max(off + bytes);
            } else {
                run.floor_rel = off;
                run.ceiling_rel = off + bytes;
            }
        }
        fault_sites::record(
            (*writer).pc,
            FaultSite {
                source_pc,
                kind: FaultKind::Memory {
                    scratch_a: 16,
                    scratch_b: 17,
                    scratch_c: 31,
                    access_bytes: plan.access_bytes,
                    write: plan.write,
                },
            },
        );
        gum::gum_arm64_writer_put_instruction(writer, (plan.run_word & !(31 << 5)) | (16 << 5));
        if let Some(disp) = plan.writeback_offset {
            // 写回:先客体基址寄存器,再钉住值;已验证区间相对新基址平移。
            emit_add_signed(writer, plan.rn, disp);
            emit_add_signed(writer, 17, disp);
            emit_add_signed(writer, 16, disp);
            run.floor_rel -= disp;
            run.ceiling_rel -= disp;
        }

    }
}

/// 按 run 规则分发射访存计划;word 是原始指令字。
pub(super) unsafe fn emit_maybe_run(
    writer: *mut gum::GumArm64Writer,
    state: &CallbackState,
    plan: MemoryPlan,
    word: u32,
    source_pc: u64,
    run: &mut RunState,
) {
    if run_eligible(state, &plan) {
        if run.matches(&plan) {
            // 加载目标覆盖基址寄存器时,本次访存仍用旧钉住值(语义正确),
            // 但钉住值随即过期:发出后立即结束 run。
            let kills_base = plan.kills_base;
            unsafe { emit_run_member(writer, state, &plan, source_pc, run) };
            if kills_base {
                run.flush(writer);
            }
        } else if plan.kills_base {
            // 基址会被自身覆盖的访存不作为 run 起点。
            run.flush(writer);
            unsafe { emit_memory_plan(writer, state, plan, source_pc) };
        } else {
            run.flush(writer);
            unsafe { emit_run_start(writer, state, &plan, source_pc, run) };
        }
    } else {
        run.flush(writer);
        unsafe { emit_memory_plan(writer, state, plan, source_pc) };
    }
}
