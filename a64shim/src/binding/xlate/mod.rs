//! ARM64 客体逻辑地址到执行进程地址的指令级转换。

use core::sync::atomic::Ordering;

use decode::{
    atomic_plan, cache_maintenance_plan, dc_zva_plan, has_sp_operand, has_unhandled_memory_operand,
    is_pair_instruction, pair_plan, register_offset_plan, replicate_vector_plan,
    signed_integer_plan, single_lane_structure_plan, sp_operand_roles, structure_vector_plan,
    unsigned_integer_plan, unsigned_vector_plan,
};
use emit::{
    emit_logical_pc_relative, emit_literal_load, emit_memory_plan, emit_sp_arithmetic,
    emit_unsupported,
};
use run::emit_maybe_run;
use crate::binding::CallbackState;
use crate::cbinding::gum;

mod decode;
mod emit;
mod run;
mod whitelist;

pub use run::RunState;
pub use whitelist::verbatim_run_safe;

pub unsafe fn rewrite(
    writer: *mut gum::GumArm64Writer,
    state: &CallbackState,
    instruction: &gum::cs_insn,
    word: u32,
    run: &mut RunState,
) -> bool {
    let native_base = state.code_native_base.load(Ordering::Acquire);
    if native_base == 0 {
        return false;
    }
    let source_pc =
        state.code_logical_base.load(Ordering::Acquire) + (instruction.address - native_base);
    let rn = (word >> 5) & 31;
    let rd = word & 31;
    let add_sub_immediate = (word & 0x1f00_0000) == 0x1100_0000;
    let add_sub_extended = (word & 0x1f20_0000) == 0x0b20_0000;
    let logical_immediate = (word & 0x1f00_0000) == 0x1200_0000;
    let (operand_sp_read, operand_sp_write) = sp_operand_roles(instruction);
    let sp_read =
        rn == 31 && (add_sub_immediate || add_sub_extended || logical_immediate && operand_sp_read);
    let sp_write = rd == 31
        && ((add_sub_immediate || add_sub_extended) && (word & (1 << 29)) == 0
            || logical_immediate && operand_sp_write);
    if sp_read || sp_write {
        run.flush(writer);
        unsafe { emit_sp_arithmetic(writer, word, sp_read, sp_write) };
    } else if (word & 0x1f00_0000) == 0x1000_0000 {
        run.flush(writer);
        unsafe { emit_logical_pc_relative(writer, state, word, instruction.address) };
    } else if (word & 0x3b00_0000) == 0x1800_0000 {
        run.flush(writer);
        unsafe { emit_literal_load(writer, state, source_pc, word) };
    } else if (word & 0x3f00_0000) == 0x3900_0000 {
        if (word & 0xc0_0000) == 0x80_0000 && (word >> 30) == 3 {
            // PRFM 是可忽略的提示;不把越界逻辑地址预取到宿主。
            // nop 不触碰任何寄存器,run 保持激活。
            unsafe { gum::gum_arm64_writer_put_instruction(writer, 0xd503_201f) };
        } else {
            unsafe {
                emit_maybe_run(writer, state, unsigned_integer_plan(word), source_pc, run)
            };
        }
    } else if (word & 0x3f00_0000) == 0x3d00_0000 {
        unsafe { emit_maybe_run(writer, state, unsigned_vector_plan(word), source_pc, run) };
    } else if is_pair_instruction(instruction.id) {
        if let Some(plan) = pair_plan(word, instruction.id) {
            unsafe { emit_maybe_run(writer, state, plan, source_pc, run) };
        } else {
            run.flush(writer);
            emit_unsupported(writer, source_pc, word);
        }
    } else if (word & 0x3b20_0000) == 0x3800_0000 {
        if let Some(plan) = signed_integer_plan(word) {
            unsafe { emit_maybe_run(writer, state, plan, source_pc, run) };
        } else {
            run.flush(writer);
            emit_unsupported(writer, source_pc, word);
        }
    } else if let Some(plan) = register_offset_plan(word) {
        run.flush(writer);
        unsafe { emit_memory_plan(writer, state, plan, source_pc) };
    } else if let Some(plan) = structure_vector_plan(instruction, word) {
        /* ld1-4/st1-4 立即数后索引写回纳入 run 摊销(任务 3);
         * 寄存器偏移形态仍走全量路径(run_eligible 拒绝)。 */
        unsafe { emit_maybe_run(writer, state, plan, source_pc, run) };
    } else if let Some(plan) = replicate_vector_plan(instruction, word) {
        run.flush(writer);
        unsafe { emit_memory_plan(writer, state, plan, source_pc) };
    } else if let Some(plan) = single_lane_structure_plan(instruction, word) {
        run.flush(writer);
        unsafe { emit_memory_plan(writer, state, plan, source_pc) };
    } else if let Some(plan) = atomic_plan(instruction, word) {
        run.flush(writer);
        unsafe { emit_memory_plan(writer, state, plan, source_pc) };
    } else if let Some(plan) = dc_zva_plan(word) {
        run.flush(writer);
        unsafe { emit_memory_plan(writer, state, plan, source_pc) };
    } else if let Some(plan) = cache_maintenance_plan(word) {
        run.flush(writer);
        unsafe { emit_memory_plan(writer, state, plan, source_pc) };
    } else if (word & 0xff00_0000) == 0xd800_0000 {
        // xpaclri 等指针认证提示:nop 化,run 保持激活。
        unsafe { gum::gum_arm64_writer_put_instruction(writer, 0xd503_201f) };
    } else if has_unhandled_memory_operand(instruction, word) {
        run.flush(writer);
        emit_unsupported(writer, source_pc, word);
    } else if has_sp_operand(instruction) {
        run.flush(writer);
        emit_unsupported(writer, source_pc, word);
    } else {
        return false;
    }
    true
}
