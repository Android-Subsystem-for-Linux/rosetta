//! x87 物理槽、TOP、FTW 与异常提交的共享状态机。
mod arithmetic;
mod compare;
mod integer;
mod integral;
mod load;
mod narrow;
mod sqrt;
mod store;
mod unary;

use super::*;

const QNAN_LOW: u64 = 0xc000_0000_0000_0000;
const QNAN_HIGH: u64 = 0xffff;
const TAG_EMPTY: u64 = 3;
const OVERFLOW: u64 = 1 | (1 << 8);
const UNDERFLOW: u64 = 2 << 8;

impl Compiler {
    pub(in crate::backend) fn x64_x87(
        &mut self,
        instruction: &Instruction,
        operation: X87Operation,
    ) -> Result<(), CompileError> {
        match operation {
            X87Operation::Load { source } => self.x87_load(instruction, source),
            X87Operation::Store { destination, pop } => {
                self.x87_store(instruction, destination, pop)
            }
            X87Operation::StoreInteger {
                address,
                width,
                pop,
                truncate,
            } => self.x87_store_integer(instruction, address, width, pop, truncate),
            X87Operation::Sign { absolute } => {
                self.x87_sign(instruction, absolute);
                Ok(())
            }
            X87Operation::Compare {
                other,
                ordered,
                result,
                pop,
            } => {
                self.x87_compare(instruction, other, ordered, result, pop);
                Ok(())
            }
            X87Operation::Binary {
                kind,
                destination,
                source,
                pop,
            } => self.x87_binary(instruction, kind, destination, source, pop),
            X87Operation::SquareRoot => {
                self.x87_sqrt(instruction);
                Ok(())
            }
            X87Operation::RoundIntegral => {
                self.x87_round_integral(instruction);
                Ok(())
            }
            X87Operation::Exchange { other } => {
                self.x87_exchange(instruction, other);
                Ok(())
            }
            X87Operation::Wait => {
                self.x87_wait(instruction);
                Ok(())
            }
        }
    }

    fn x87_wait(&mut self, instruction: &Instruction) {
        self.load64(16, Frame::X87_STATUS);
        dynasm!(self.code; .arch aarch64; bic x16, x16, x16, LSL 16; ubfx x16, x16, 16, 6);
        let ready = self.code.new_dynamic_label();
        self.zero_condition(16, false, false, ready);
        // Linux #MF si_code 优先级。非规格化输入与下溢共用 FPE_FLTUND。
        for (bit, kind) in [
            (0, ExitKind::X64InvalidOperation),
            (2, ExitKind::X64DivideByZero),
            (3, ExitKind::X64Overflow),
            (1, ExitKind::X64Underflow),
            (4, ExitKind::X64Underflow),
            (5, ExitKind::X64InexactResult),
        ] {
            let fault = self.x64_fault_label(instruction, kind);
            self.x64_bit_condition(16, bit, true, fault);
        }
        self.code.dynamic_label(ready);
    }

    fn x87_read_stack(&mut self, index: u8) {
        self.load64(23, Frame::X87_STATUS);
        dynasm!(self.code; .arch aarch64; ubfx x16, x23, 27, 3);
        if index != 0 {
            dynasm!(self.code; .arch aarch64; add x16, x16, u32::from(index); and x16, x16, 7);
        }
        dynasm!(self.code; .arch aarch64;
            lsl x25, x16, 4;
            add x25, x28, x25;
            ldr x17, [x25, Frame::X87];
            ldrh w18, [x25, Frame::X87 + 8];
            lsl x24, x16, 1;
            add x24, x24, 32;
            lsr x24, x23, x24;
            and x26, x24, 3
        );
        let empty = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; cmp x26, 3; b.eq =>empty; mov x24, xzr; b =>done; =>empty);
        self.constant(17, QNAN_LOW);
        self.constant(18, QNAN_HIGH);
        self.constant(24, 1 | UNDERFLOW);
        self.constant(26, 2);
        self.code.dynamic_label(done);
    }

    fn x87_apply_exceptions(&mut self, instruction: &Instruction) {
        let no_stack = self.code.new_dynamic_label();
        let overflow = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; cbz x24, =>done);
        self.load64(23, Frame::X87_STATUS);
        dynasm!(self.code; .arch aarch64;
            and x16, x24, 0x3f;
            lsl x16, x16, 16;
            orr x23, x23, x16;
            ubfx x16, x24, 8, 2;
            cbz x16, =>no_stack
        );
        self.constant(25, 1 << 22);
        dynasm!(self.code; .arch aarch64; orr x23, x23, x25; cmp x16, 1; b.eq =>overflow);
        self.constant(25, 1 << 25);
        dynasm!(self.code; .arch aarch64; bic x23, x23, x25; b =>no_stack; =>overflow);
        self.constant(25, 1 << 25);
        dynasm!(self.code; .arch aarch64; orr x23, x23, x25; =>no_stack);
        self.store64(23, Frame::X87_STATUS);
        dynasm!(self.code; .arch aarch64;
            and x16, x24, 0x3f;
            mvn x25, x23;
            and x16, x16, x25;
            and x16, x16, 0x3f
        );
        let fault = self.x64_fault_label(instruction, ExitKind::X64InvalidOperation);
        self.zero_condition(16, false, true, fault);
        self.code.dynamic_label(done);
    }

    fn x87_push(&mut self, instruction: &Instruction) {
        self.load64(23, Frame::X87_STATUS);
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64;
            ubfx x16, x23, 27, 3;
            add x16, x16, 7;
            and x16, x16, 7;
            ubfx x25, x24, 8, 2;
            cbnz x25, =>done;
            lsl x25, x16, 1;
            add x25, x25, 32;
            lsr x25, x23, x25;
            and x25, x25, 3;
            cmp x25, 3;
            b.eq =>done
        );
        dynasm!(self.code; .arch aarch64; and x24, x24, 0x3f);
        self.constant(25, OVERFLOW);
        dynasm!(self.code; .arch aarch64; orr x24, x24, x25);
        self.constant(17, QNAN_LOW);
        self.constant(18, QNAN_HIGH);
        self.constant(26, 2);
        self.code.dynamic_label(done);
        self.x87_apply_exceptions(instruction);
        self.load64(23, Frame::X87_STATUS);
        dynasm!(self.code; .arch aarch64; ubfx x16, x23, 27, 3; add x16, x16, 7; and x16, x16, 7);
        self.x87_update_top();
        self.x87_set_tag();
        self.x87_write_data();
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
    }

    fn x87_write_stack(&mut self, instruction: &Instruction, index: u8, pop: bool) {
        self.load64(23, Frame::X87_STATUS);
        dynasm!(self.code; .arch aarch64; ubfx x16, x23, 27, 3);
        if index != 0 {
            dynasm!(self.code; .arch aarch64; add x16, x16, u32::from(index); and x16, x16, 7);
        }
        self.x87_set_tag();
        self.x87_write_data();
        if pop {
            self.x87_pop(instruction);
        } else {
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        }
    }

    fn x87_pop(&mut self, instruction: &Instruction) {
        self.load64(23, Frame::X87_STATUS);
        dynasm!(self.code; .arch aarch64;
            ubfx x24, x23, 27, 3;
            add x16, x24, 1;
            and x16, x16, 7
        );
        self.x87_update_top();
        dynasm!(self.code; .arch aarch64; mov x16, x24);
        self.constant(26, TAG_EMPTY);
        self.x87_set_tag();
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
    }

    fn x87_update_top(&mut self) {
        self.constant(25, 0x3800_0000);
        dynasm!(self.code; .arch aarch64;
            bic x23, x23, x25;
            lsl x25, x16, 27;
            orr x23, x23, x25
        );
        self.store64(23, Frame::X87_STATUS);
    }

    fn x87_set_tag(&mut self) {
        self.load64(23, Frame::X87_STATUS);
        dynasm!(self.code; .arch aarch64;
            lsl x24, x16, 1;
            mov x25, 3;
            lsl x25, x25, x24;
            lsl x25, x25, 32;
            mvn x25, x25;
            and x23, x23, x25;
            lsl x25, x26, x24;
            lsl x25, x25, 32;
            orr x23, x23, x25
        );
        self.store64(23, Frame::X87_STATUS);
    }

    fn x87_write_data(&mut self) {
        dynasm!(self.code; .arch aarch64;
            lsl x24, x16, 4;
            add x24, x28, x24;
            str x17, [x24, Frame::X87];
            str xzr, [x24, Frame::X87 + 8];
            strh w18, [x24, Frame::X87 + 8]
        );
    }

    fn x87_tag_from_value(&mut self) {
        let zero = self.code.new_dynamic_label();
        let special = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        self.constant(25, 0x7fff);
        dynasm!(self.code; .arch aarch64;
            mov x26, xzr;
            and x16, x18, 0x7fff;
            cbz x16, =>zero;
            cmp x16, x25;
            b.eq =>special;
            b =>done;
            =>zero;
            cbnz x17, =>special;
            mov x26, 1;
            b =>done;
            =>special;
            mov x26, 2;
            =>done
        );
    }
}
