//! SSE4.2 字符串矩阵、长度、极性、标志和结果提交。
#![expect(
    clippy::useless_conversion,
    reason = "dynasm 动态寄存器包装展开为宏所需的同类型 Into，不能用普通 Rust 语法替代"
)]
use super::*;

impl Compiler {
    pub(in crate::backend) fn x64_string_compare(
        &mut self,
        instruction: &Instruction,
        implicit: bool,
        result: StringCompareResult,
        left: u8,
        right: VectorSource,
        control: u8,
    ) -> Result<(), CompileError> {
        self.known_flags = None;
        self.vector_index(left)?;
        self.vector_move(18, left, SimdWidth::Quad)?;
        match right {
            VectorSource::Register(register) => {
                self.vector_index(register)?;
                self.vector_move(19, register, SimdWidth::Quad)?;
            }
            VectorSource::Memory { address, aligned } => {
                if !self.vector_address(instruction, address, 16, aligned)? {
                    return Ok(());
                }
                self.vector_load(instruction, SimdWidth::Quad);
                self.x64_read_barrier();
                self.vector_move(19, 16, SimdWidth::Quad)?;
            }
        }
        let word = control & 1 != 0;
        if implicit {
            self.string_implicit_length(18, word, 20);
            self.string_implicit_length(19, word, 21);
        } else {
            let left = self.read(Value::Register(Register::Gpr(0)), 23)?;
            self.string_clamp_length(left, word, 20);
            let right = self.read(Value::Register(Register::Gpr(2)), 23)?;
            self.string_clamp_length(right, word, 21);
        }
        match (control >> 2) & 3 {
            0 => self.string_equal_any(control),
            1 => self.string_range(control),
            2 => self.string_equal_each(control),
            _ => self.string_equal_ordered(control),
        }
        self.string_polarity(control);
        self.string_flags(control);
        match result {
            StringCompareResult::Index => self.string_index(control)?,
            StringCompareResult::Mask => self.string_mask(control)?,
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    fn string_clamp_length(&mut self, register: u8, word: bool, destination: u8) {
        let clamp = self.code.new_dynamic_label();
        let clamp_negative = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        let count: u8 = if word { 8 } else { 16 };
        dynasm!(self.code; .arch aarch64; sxtw x23, W(register); cmp x23, u32::from(count); b.gt =>clamp);
        self.constant(16, (-(count as i64)) as u64);
        dynasm!(self.code; .arch aarch64;
            cmp x23, x16;
            b.lt =>clamp;
            cmn x23, 0;
            b.mi =>clamp_negative;
            b =>done;
            =>clamp_negative;
            neg x23, x23;
            b =>done;
            =>clamp;
            mov x23, u64::from(count);
            =>done;
            fmov D(destination), x23
        );
    }

    fn string_implicit_length(&mut self, source: u8, word: bool, destination: u8) {
        let loop_label = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        let count: u8 = if word { 8 } else { 16 };
        dynasm!(self.code; .arch aarch64; mov x23, xzr; =>loop_label; mov x24, x23);
        self.string_lane(source, word, false);
        dynasm!(self.code; .arch aarch64;
            cbz x16, =>done;
            add x23, x23, 1;
            cmp x23, u32::from(count);
            b.ne =>loop_label;
            =>done;
            fmov D(destination), x23
        );
    }

    fn string_lane(&mut self, source: u8, word: bool, signed: bool) {
        if word {
            dynasm!(self.code; .arch aarch64;
                lsl x16, x24, 1;
                add x16, x16, x16, LSL 8;
                add x16, x16, 0x100
            );
        } else {
            dynasm!(self.code; .arch aarch64; mov x16, x24);
        }
        let duplicate = if word { 0x4e02_0c00 } else { 0x4e01_0c00 };
        self.code.push_u32(duplicate | (16 << 5) | 16);
        self.code
            .push_u32(0x4e00_0000 | (16 << 16) | (u32::from(source) << 5) | 16);
        self.code.push_u32(0x1e26_0000 | (16 << 5) | 16);
        if word {
            dynasm!(self.code; .arch aarch64; and x16, x16, 0xffff);
            if signed {
                dynasm!(self.code; .arch aarch64; sxth x16, w16);
            }
        } else {
            dynasm!(self.code; .arch aarch64; and x16, x16, 0xff);
            if signed {
                dynasm!(self.code; .arch aarch64; sxtb x16, w16);
            }
        }
    }

    fn string_override(&mut self, control: u8) {
        let valid = self.code.new_dynamic_label();
        let invalid_left = self.code.new_dynamic_label();
        let only_right = self.code.new_dynamic_label();
        let zero = self.code.new_dynamic_label();
        let one = self.code.new_dynamic_label();
        let even = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        let mode = (control >> 2) & 3;
        dynasm!(self.code; .arch aarch64;
            fmov x17, d20;
            cmp x24, x17;
            b.hs =>invalid_left;
            fmov x17, d21;
            cmp x23, x17;
            b.hs =>zero;
            b =>valid;
            =>invalid_left;
            fmov x17, d21;
            cmp x23, x17;
            b.lo =>only_right
        );
        if mode >= 2 {
            dynasm!(self.code; .arch aarch64; b =>one);
        } else {
            dynasm!(self.code; .arch aarch64; b =>zero);
        }
        self.code.dynamic_label(only_right);
        if mode == 3 {
            dynasm!(self.code; .arch aarch64; b =>one);
        } else {
            dynasm!(self.code; .arch aarch64; b =>zero);
        }
        self.code.dynamic_label(valid);
        self.string_lane(18, control & 1 != 0, control & 2 != 0);
        dynasm!(self.code; .arch aarch64; mov x17, x16; mov x26, x24; mov x24, x23);
        self.string_lane(19, control & 1 != 0, control & 2 != 0);
        dynasm!(self.code; .arch aarch64; mov x24, x26);
        if mode == 1 {
            dynasm!(self.code; .arch aarch64; cmp x17, x16; tbz x24, 0, =>even);
            if control & 2 == 0 {
                dynasm!(self.code; .arch aarch64;
                    cset x18, hs;
                    b =>done;
                    =>even;
                    cset x18, ls;
                    b =>done
                );
            } else {
                dynasm!(self.code; .arch aarch64;
                    cset x18, ge;
                    b =>done;
                    =>even;
                    cset x18, le;
                    b =>done
                );
            }
        } else {
            dynasm!(self.code; .arch aarch64; cmp x16, x17; cset x18, eq; b =>done);
        }
        self.code.dynamic_label(zero);
        dynasm!(self.code; .arch aarch64; mov x18, xzr; b =>done);
        self.code.dynamic_label(one);
        dynasm!(self.code; .arch aarch64; mov x18, 1; =>done);
    }

    fn string_set_bit(&mut self) {
        let skip = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64;
            cbz x18, =>skip;
            mov x16, 1;
            lsl x16, x16, x23;
            orr x25, x25, x16;
            =>skip
        );
    }

    fn string_equal_any(&mut self, control: u8) {
        let outer = self.code.new_dynamic_label();
        let inner = self.code.new_dynamic_label();
        let count: u8 = if control & 1 != 0 { 8 } else { 16 };
        dynasm!(self.code; .arch aarch64;
            mov x25, xzr;
            mov x23, xzr;
            =>outer;
            mov x24, xzr;
            =>inner
        );
        self.string_override(control);
        self.string_set_bit();
        dynasm!(self.code; .arch aarch64;
            add x24, x24, 1;
            cmp x24, u32::from(count);
            b.ne =>inner;
            add x23, x23, 1;
            cmp x23, u32::from(count);
            b.ne =>outer
        );
    }

    fn string_range(&mut self, control: u8) {
        let outer = self.code.new_dynamic_label();
        let inner = self.code.new_dynamic_label();
        let count: u8 = if control & 1 != 0 { 8 } else { 16 };
        dynasm!(self.code; .arch aarch64;
            mov x25, xzr;
            mov x23, xzr;
            =>outer;
            mov x24, xzr;
            =>inner
        );
        self.string_override(control);
        dynasm!(self.code; .arch aarch64; fmov d23, x18; add x24, x24, 1);
        self.string_override(control);
        dynasm!(self.code; .arch aarch64; fmov x26, d23; and x18, x18, x26);
        self.string_set_bit();
        dynasm!(self.code; .arch aarch64;
            add x24, x24, 1;
            cmp x24, u32::from(count);
            b.ne =>inner;
            add x23, x23, 1;
            cmp x23, u32::from(count);
            b.ne =>outer
        );
    }

    fn string_equal_each(&mut self, control: u8) {
        let loop_label = self.code.new_dynamic_label();
        let count: u8 = if control & 1 != 0 { 8 } else { 16 };
        dynasm!(self.code; .arch aarch64; mov x25, xzr; mov x23, xzr; =>loop_label; mov x24, x23);
        self.string_override(control);
        self.string_set_bit();
        dynasm!(self.code; .arch aarch64; add x23, x23, 1; cmp x23, u32::from(count); b.ne =>loop_label);
    }

    fn string_equal_ordered(&mut self, control: u8) {
        let outer = self.code.new_dynamic_label();
        let inner = self.code.new_dynamic_label();
        let invalid = self.code.new_dynamic_label();
        let next = self.code.new_dynamic_label();
        let count: u8 = if control & 1 != 0 { 8 } else { 16 };
        dynasm!(self.code; .arch aarch64;
            mov x25, (1 << count) - 1;
            mov x23, xzr;
            =>outer;
            fmov d22, x23;
            mov x24, xzr;
            =>inner;
            fmov x16, d22;
            add x23, x24, x16
        );
        self.string_override(control);
        dynasm!(self.code; .arch aarch64;
            cbz x18, =>invalid;
            add x24, x24, 1;
            fmov x16, d22;
            mov x17, u64::from(count);
            sub x17, x17, x16;
            cmp x24, x17;
            b.ne =>inner;
            b =>next;
            =>invalid;
            fmov x16, d22;
            mov x17, 1;
            lsl x17, x17, x16;
            mvn x17, x17;
            and x25, x25, x17;
            =>next;
            fmov x23, d22;
            add x23, x23, 1;
            cmp x23, u32::from(count);
            b.ne =>outer
        );
    }

    fn string_polarity(&mut self, control: u8) {
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; mov x26, x25);
        match (control >> 4) & 3 {
            1 => {
                let count: u8 = if control & 1 != 0 { 8 } else { 16 };
                self.constant(16, (1 << count) - 1);
                dynasm!(self.code; .arch aarch64; eor x26, x26, x16);
            }
            3 => {
                dynasm!(self.code; .arch aarch64;
                    fmov x16, d21;
                    mov x17, 1;
                    lsl x17, x17, x16;
                    sub x17, x17, 1;
                    eor x26, x26, x17
                );
            }
            _ => {}
        }
        self.code.dynamic_label(done);
    }

    fn string_flags(&mut self, control: u8) {
        self.load64(23, Frame::FLAGS);
        self.constant(16, 0x8d5);
        dynasm!(self.code; .arch aarch64;
            bic x23, x23, x16;
            cmp x26, 0;
            cset x16, ne;
            fmov x17, d21;
            mov x18, if control & 1 != 0 { 8 } else { 16 };
            cmp x17, x18;
            cset x17, lt;
            lsl x17, x17, 6;
            orr x16, x16, x17;
            fmov x17, d20;
            cmp x17, x18;
            cset x17, lt;
            lsl x17, x17, 7;
            orr x16, x16, x17;
            and x17, x26, 1;
            lsl x17, x17, 11;
            orr x16, x16, x17;
            orr x23, x23, x16
        );
        self.store64(23, Frame::FLAGS);
        let deferred = Frame::DEFERRED as i32;
        dynasm!(self.code; .arch aarch64;
            stp xzr, xzr, [x28, deferred];
            stp xzr, xzr, [x28, deferred + 16];
            mov x19, xzr;
            mov x20, xzr;
            mov x21, xzr;
            mov x22, xzr
        );
    }

    fn string_index(&mut self, control: u8) -> Result<(), CompileError> {
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; cbnz x26, =>done; mov x16, if control & 1 != 0 { 8 } else { 16 });
        let nonzero = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; b =>nonzero; =>done);
        if control & 0x40 == 0 {
            dynasm!(self.code; .arch aarch64; rbit x16, x26; clz x16, x16);
        } else {
            dynasm!(self.code; .arch aarch64; clz w16, w26; mov x17, 31; sub x16, x17, x16);
        }
        self.code.dynamic_label(nonzero);
        self.write(Register::Gpr(1), 16, Width::Double)
    }

    fn string_mask(&mut self, control: u8) -> Result<(), CompileError> {
        self.code
            .push_u32(0x6e20_1c00 | (16 << 16) | (16 << 5) | 16);
        if control & 0x40 == 0 {
            dynasm!(self.code; .arch aarch64; and x16, x26, 0xffff);
            self.vector_insert_general_lane(16, 0, Width::Half, 16);
        } else {
            let (count, width) = if control & 1 != 0 {
                (8, Width::Half)
            } else {
                (16, Width::Byte)
            };
            for index in 0..count {
                dynasm!(self.code; .arch aarch64; lsr x16, x26, index; and x16, x16, 1; neg w16, w16);
                self.vector_insert_general_lane(16, index as u8, width, 16);
            }
        }
        self.vector_move(0, 16, SimdWidth::Quad)
    }
}
