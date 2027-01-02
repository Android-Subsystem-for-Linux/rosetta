//! 冷路径 Rust Helper 跳板调用发射：用 `ADR x16; MOV w26; LDR x17, [x28, #HELPERS]; BR x17`
//! 替代 `BLR`，不触碰 `x18`/`x29`/`x30` 且保持产物 100% SHC3 位置无关。
use super::*;
use crate::helpers::HelperId;

impl Compiler {
    /// 发射单返回点冷路径 Helper 调用（Helper 返回增量 0）。
    /// `gpr_writes` 为 Helper 经 `HelperContext::gpr` 改写的 guest GPR 位图。
    pub(in crate::backend) fn emit_helper_call(&mut self, id: HelperId, gpr_writes: u32) {
        let ret = self.code.new_dynamic_label();
        let adr_word = self.offset() / 4;
        dynasm!(self.code; .arch aarch64
            ; adr x16, =>ret
            ; mov w26, id as u32
            ; ldr x17, [x28, Frame::HELPERS]
        );
        let br_word = self.offset() / 4;
        dynasm!(self.code; .arch aarch64
            ; br x17
            ; =>ret
        );
        let ret_word = self.offset() / 4;
        self.shadows
            .record_helper_call(adr_word, br_word, [ret_word, 0], 1, gpr_writes);
    }

    /// 发射双返回点 x87 Helper 调用：未屏蔽异常返回 0 写回 `X87_STATUS` 并转 `#MF`；
    /// 正常完成返回 +8 字节直接落到下一条指令（调用方随即可登记 `next_pc` 或继续 guest 存储）。
    pub(in crate::backend) fn emit_x87_helper_call(
        &mut self,
        instruction: &Instruction,
        id: HelperId,
    ) {
        self.emit_x87_helper_call_at(instruction.pc, instruction.length, id);
    }

    pub(in crate::backend) fn emit_x87_helper_call_at(
        &mut self,
        pc: u64,
        length: u8,
        id: HelperId,
    ) {
        let fault = self.code.new_dynamic_label();
        self.x87_fault_dispatches
            .push((fault, pc, length, self.active_layout));
        let ret = self.code.new_dynamic_label();
        let adr_word = self.offset() / 4;
        dynasm!(self.code; .arch aarch64
            ; adr x16, =>ret
            ; mov w26, id as u32
            ; ldr x17, [x28, Frame::HELPERS]
        );
        let br_word = self.offset() / 4;
        dynasm!(self.code; .arch aarch64
            ; br x17
            ; =>ret
        );
        let fault_word = self.offset() / 4;
        self.store64(23, Frame::X87_STATUS);
        dynasm!(self.code; .arch aarch64; b =>fault);
        let ok_word = self.offset() / 4;
        debug_assert_eq!(ok_word - fault_word, 2);
        self.shadows
            .record_helper_call(adr_word, br_word, [fault_word, ok_word], 2, 0);
    }

    /// 发射双返回点 SIMD 浮点 Helper 调用：返回 0 时保留 `instruction.pc` 检查点并按 `x23`
    /// 异常位分派 `#XM`；返回 8 时跳过 2 条故障指令直接进入 `ok_pc` 检查点。
    pub(in crate::backend) fn emit_fp_helper_call(
        &mut self,
        instruction: &Instruction,
        id: HelperId,
        ok_pc: Pc,
        ok_layout: u32,
    ) {
        let fault = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        let ret = self.code.new_dynamic_label();
        let adr_word = self.offset() / 4;
        dynasm!(self.code; .arch aarch64
            ; adr x16, =>ret
            ; mov w26, id as u32
            ; ldr x17, [x28, Frame::HELPERS]
        );
        let br_word = self.offset() / 4;
        dynasm!(self.code; .arch aarch64
            ; br x17
            ; =>ret
        );
        let fault_word = self.offset() / 4;
        dynasm!(self.code; .arch aarch64
            ; mov x16, x23
            ; b =>fault
        );
        let ok_word = self.offset() / 4;
        debug_assert_eq!(ok_word - fault_word, 2);
        self.shadows
            .record_helper_call(adr_word, br_word, [fault_word, ok_word], 2, 0);
        self.checkpoint(ok_pc, ok_layout, false);
        dynasm!(self.code; .arch aarch64; b =>done);
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        self.code.dynamic_label(fault);
        self.vector_fp_faults(instruction);
        self.checkpoint(ok_pc, ok_layout, false);
        self.code.dynamic_label(done);
    }
}
