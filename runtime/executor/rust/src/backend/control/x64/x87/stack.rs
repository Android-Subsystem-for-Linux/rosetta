//! x87 栈与符号操作内联快路径：`FXCH`、`FCHS`/`FABS`、`FFREE`/`FFREEP`、`FINCSTP`/`FDECSTP`。
use super::*;

impl Compiler {
    pub(super) fn x87_sign(&mut self, instruction: &Instruction, absolute: bool) {
        self.known_flags = None;
        let next_pc = Pc::Guest(instruction.next_pc_for(self.isa));
        let done = self.code.new_dynamic_label();
        let fallback = self.x87_queue_fallback(
            instruction,
            HelperId::X87Sign,
            23,
            u64::from(absolute),
            done,
            Some(next_pc),
        );
        self.load64(25, Frame::X87_STATUS);
        dynasm!(self.code; .arch aarch64; ubfx x26, x25, 27, 3);
        self.x87_read_tag(16, 17, 25, 26);
        dynasm!(self.code; .arch aarch64; cmp x16, 3);
        self.x87_b_cond(0, fallback);
        self.x87_slot_addr(17, 26);
        dynasm!(self.code; .arch aarch64; ldrh w24, [x17, 8]);
        if absolute {
            dynasm!(self.code; .arch aarch64; and w24, w24, 0x7fff);
        } else {
            dynasm!(self.code; .arch aarch64; eor w24, w24, 0x8000);
        }
        // 非空槽的 FCHS/FABS 仅单条半字写，无需 X87Completion。
        dynasm!(self.code; .arch aarch64; strh w24, [x17, 8]);
        self.checkpoint(next_pc, 0, false);
        self.code.dynamic_label(done);
    }

    pub(super) fn x87_exchange(&mut self, instruction: &Instruction, other: u8) {
        self.known_flags = None;
        let next_pc = Pc::Guest(instruction.next_pc_for(self.isa));
        let done = self.code.new_dynamic_label();
        let fallback = self.x87_queue_fallback(
            instruction,
            HelperId::X87Exchange,
            23,
            u64::from(other),
            done,
            Some(next_pc),
        );
        self.load64(25, Frame::X87_STATUS);
        dynasm!(self.code; .arch aarch64; ubfx x23, x25, 27, 3);
        let idx = u32::from(other & 7);
        if idx == 0 {
            dynasm!(self.code; .arch aarch64; mov x24, x23);
        } else {
            dynasm!(self.code; .arch aarch64
                ; add x24, x23, idx
                ; and x24, x24, 7
            );
        }
        self.x87_read_tag(26, 17, 25, 23);
        dynasm!(self.code; .arch aarch64; cmp x26, 3);
        self.x87_b_cond(0, fallback);
        self.x87_read_tag(16, 17, 25, 24);
        dynasm!(self.code; .arch aarch64; cmp x16, 3);
        self.x87_b_cond(0, fallback);
        if idx != 0 {
            self.x87_exchange_swap_tags();
        }
        // 将两槽规范 10 字节值（高 6 字节清零）装入 q17/q18 供提交与异步恢复共享。
        self.x87_slot_addr(26, 23);
        dynasm!(self.code; .arch aarch64
            ; ldp x16, x17, [x26]
            ; uxth w17, w17
            ; fmov d17, x16
        );
        self.code.push_u32(0x4e18_1c00 | (17 << 5) | 17); // INS v17.d[1], x17
        self.x87_slot_addr(17, 24);
        dynasm!(self.code; .arch aarch64
            ; ldp x16, x17, [x17]
            ; uxth w17, w17
            ; fmov d18, x16
        );
        self.code.push_u32(0x4e18_1c00 | (17 << 5) | 18); // INS v18.d[1], x17
        self.x87_slot_addr(17, 24);
        let swap_layout = self.layout(Layout {
            complete_x87: Some(Box::new(X87Completion::SwapSlots {
                slot0_reg: 23,
                slot1_reg: 24,
                status_reg: 25,
            })),
            ..Layout::default()
        });
        self.checkpoint(next_pc, swap_layout, false);
        dynasm!(self.code; .arch aarch64
            ; str q18, [x26]
            ; str q17, [x17]
        );
        self.store64(25, Frame::X87_STATUS);
        self.checkpoint(next_pc, 0, false);
        self.code.dynamic_label(done);
    }

    /// 交换 `x25` 中物理槽 `x23`（原 tag `x26`）与 `x24`（原 tag `x16`，位移在 `x17`）的 2-bit FTW。
    fn x87_exchange_swap_tags(&mut self) {
        dynasm!(self.code; .arch aarch64
            ; fmov d19, x16
            ; mov x16, 3
            ; lsl x16, x16, x17
            ; bic x25, x25, x16
            ; lsl x16, x26, x17
            ; orr x25, x25, x16
            ; fmov x26, d19
            ; add x17, x23, x23
            ; add x17, x17, 32
            ; mov x16, 3
            ; lsl x16, x16, x17
            ; bic x25, x25, x16
            ; lsl x16, x26, x17
            ; orr x25, x25, x16
        );
    }

    pub(super) fn x87_free(&mut self, instruction: &Instruction, index: u8, pop: bool) {
        self.load64(25, Frame::X87_STATUS);
        dynasm!(self.code; .arch aarch64; ubfx x16, x25, 27, 3);
        let idx = u32::from(index & 7);
        if idx != 0 {
            dynasm!(self.code; .arch aarch64
                ; add x16, x16, idx
                ; and x16, x16, 7
            );
        }
        self.x87_set_tag_const(25, 16, 3, 17, 23);
        if pop {
            dynasm!(self.code; .arch aarch64
                ; ubfx x16, x25, 27, 3
                ; add x16, x16, 1
                ; bfi x25, x16, 27, 3
            );
        }
        self.store64(25, Frame::X87_STATUS);
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
    }

    pub(super) fn x87_step_top(&mut self, instruction: &Instruction, increment: bool) {
        self.load64(25, Frame::X87_STATUS);
        let delta = if increment { 1u32 } else { 7u32 };
        dynasm!(self.code; .arch aarch64
            ; ubfx x16, x25, 27, 3
            ; add x16, x16, delta
            ; and x25, x25, !0x0200_0000_u64
            ; bfi x25, x16, 27, 3
        );
        self.store64(25, Frame::X87_STATUS);
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
    }
}
