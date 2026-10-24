//! 跨页压栈在写入返回地址以前完成两页权限检查；普通栈槽不进入探测路径。
use super::*;
use crate::backend::control::range::ConditionalBranch;

impl Compiler {
    pub(super) fn x64_stack_write_probe(&mut self, instruction: &Instruction) {
        let ready = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64;
            add x17, x16, 7; eor x17, x17, x16);
        // A64 Linux 最小页粒度是4KiB。按映射地址判断，允许调用方的窗口仅32字节对齐。
        self.conditional_branch(
            ConditionalBranch::Bit {
                register: 17,
                bit: 12,
                nonzero: false,
            },
            ready,
        );
        if self.native_lse {
            dynasm!(self.code; .arch aarch64; add x16, x16, 7);
            self.x64_cas_probe_byte(instruction);
            dynasm!(self.code; .arch aarch64; sub x16, x16, 7);
            self.x64_cas_probe_byte(instruction);
        } else {
            self.x64_exclusive_write_probe(instruction);
        }
        self.code.dynamic_label(ready);
    }

    fn x64_cas_probe_byte(&mut self, instruction: &Instruction) {
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        // CASB WZR,WZR,[X16]；匹配时0写回0，不匹配时也必须通过写权限检查。
        self.code.push_u32(0x08bf_7e1f);
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
    }

    fn x64_exclusive_write_probe(&mut self, instruction: &Instruction) {
        self.store64(0, Frame::register_offset(0));
        let layout = self.layout(Layout {
            bindings: vec![Binding {
                register: Register::Gpr(0),
                location: Location::Frame(Register::Gpr(0)),
            }],
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), layout, false);
        dynasm!(self.code; .arch aarch64; add x16, x16, 7);
        self.x64_probe_byte(instruction, layout);
        dynasm!(self.code; .arch aarch64; sub x16, x16, 7);
        self.x64_probe_byte(instruction, layout);
        self.load64(0, Frame::register_offset(0));
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
    }

    fn x64_probe_byte(&mut self, instruction: &Instruction, layout: u32) {
        let retry = self.code.new_dynamic_label();
        self.code.dynamic_label(retry);
        self.checkpoint(Pc::Guest(instruction.pc), layout, true);
        // 成功写回的值始终等于独占读取值；并发修改使STXR失败，不能覆盖别人的新值。
        dynasm!(self.code; .arch aarch64; ldxrb w0, [x16]; stxrb w17, w0, [x16]);
        self.checkpoint(Pc::Guest(instruction.pc), layout, false);
        self.zero_condition(17, false, true, retry);
    }
}
