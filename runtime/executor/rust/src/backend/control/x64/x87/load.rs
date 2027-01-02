//! x87 `FLD`/`FILD` 内联 A64 整数快路径（100% 80 位精确，无 FPSR 副作用）。
use super::*;

const X87_CONSTANTS: [(u64, u16, u64); 7] = [
    (0x8000_0000_0000_0000, 0x3fff, 0),
    (0xd49a_784b_cd1b_8afe, 0x4000, 0),
    (0xb8aa_3b29_5c17_f0bc, 0x3fff, 0),
    (0xc90f_daa2_2168_c235, 0x4000, 0),
    (0x9a20_9a84_fbcf_f798, 0x3ffd, 0),
    (0xb172_17f7_d1cf_79ac, 0x3ffe, 0),
    (0, 0, 1),
];

fn constant_parts(constant: X87Constant) -> (u64, u16, u64) {
    let idx = match constant {
        X87Constant::One => 0,
        X87Constant::Log2Ten => 1,
        X87Constant::Log2E => 2,
        X87Constant::Pi => 3,
        X87Constant::Log10Two => 4,
        X87Constant::NaturalLogTwo => 5,
        X87Constant::Zero => 6,
    };
    X87_CONSTANTS[idx]
}

impl Compiler {
    pub(super) fn x87_load(
        &mut self,
        instruction: &Instruction,
        source: X87Source,
    ) -> Result<(), CompileError> {
        let Some(code) = self.x87_capture_source(instruction, source)? else {
            return Ok(());
        };
        self.known_flags = None;
        let next_pc = Pc::Guest(instruction.next_pc_for(self.isa));
        let done = self.code.new_dynamic_label();
        let fallback = self.x87_queue_fallback(
            instruction,
            HelperId::X87Load,
            25,
            code,
            done,
            Some(next_pc),
        );
        self.load64(25, Frame::X87_STATUS);
        dynasm!(self.code; .arch aarch64
            ; ubfx x16, x25, 27, 3
            ; sub x26, x16, 1
            ; and x26, x26, 7
        );
        self.x87_read_tag(16, 17, 25, 26);
        dynasm!(self.code; .arch aarch64; cmp x16, 3);
        self.x87_b_cond(1, fallback); // B.NE => 栈溢出回退

        let commit = self.code.new_dynamic_label();
        match source {
            X87Source::Constant(constant) => {
                let (sig, exp, tag) = constant_parts(constant);
                self.constant(23, sig);
                self.constant(24, u64::from(exp));
                dynasm!(self.code; .arch aarch64; mov x16, tag);
            }
            X87Source::Stack(index) => self.x87_load_stack(index, fallback),
            X87Source::Memory {
                width: X87Width::Single,
                ..
            } => self.x87_load_f32(fallback, commit),
            X87Source::Memory {
                width: X87Width::Double,
                ..
            } => self.x87_load_f64(fallback, commit),
            X87Source::Memory {
                width: X87Width::Extended,
                ..
            } => self.x87_load_ext80(fallback, commit),
            X87Source::IntegerMemory { width, .. } => self.x87_load_integer(width, commit),
        }

        self.code.dynamic_label(commit);
        dynasm!(self.code; .arch aarch64; bfi x25, x26, 27, 3);
        self.x87_set_tag_from_empty(25, 26, 16, 17);
        self.x87_commit_slot(instruction, 26, 23, 24, 25, 17);
        self.code.dynamic_label(done);
        Ok(())
    }

    fn x87_load_stack(&mut self, index: u8, fallback: DynamicLabel) {
        dynasm!(self.code; .arch aarch64; ubfx x16, x25, 27, 3);
        let idx = u32::from(index & 7);
        if idx != 0 {
            dynasm!(self.code; .arch aarch64
                ; add x16, x16, idx
                ; and x16, x16, 7
            );
        }
        self.x87_read_tag(24, 17, 25, 16);
        dynasm!(self.code; .arch aarch64; cmp x24, 3);
        self.x87_b_cond(0, fallback); // B.EQ => 空槽下溢回退
        self.x87_slot_addr(17, 16);
        dynasm!(self.code; .arch aarch64
            ; ldp x23, x16, [x17]
            ; uxth w16, w16
            ; mov x17, x24
            ; mov x24, x16
            ; mov x16, x17
        );
    }

    fn x87_load_f32(&mut self, fallback: DynamicLabel, commit: DynamicLabel) {
        let special = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64
            ; ubfx w16, w23, 23, 8
            ; sub w17, w16, 1
            ; cmp w17, 254
        );
        self.x87_b_cond(2, special); // B.HS => 0 / subnormal / Inf / NaN
        dynasm!(self.code; .arch aarch64
            ; lsr w24, w23, 31
            ; lsl w24, w24, 15
            ; add w16, w16, 3, lsl 12
            ; add w16, w16, 0xf80
            ; orr w24, w24, w16
            ; lsl x17, x23, 40
            ; orr x23, x17, 0x8000_0000_0000_0000
            ; mov x16, xzr
            ; b =>commit
            ; =>special
            ; tst w23, 0x7fff_ffff
        );
        self.x87_b_cond(1, fallback); // B.NE => subnormal / Inf / NaN（x23 未破坏）
        dynasm!(self.code; .arch aarch64
            ; lsr w24, w23, 16
            ; mov x23, xzr
            ; mov x16, 1
        );
    }

    fn x87_load_f64(&mut self, fallback: DynamicLabel, commit: DynamicLabel) {
        let special = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64
            ; ubfx x16, x23, 52, 11
            ; sub x17, x16, 1
            ; cmp x17, 2046
        );
        self.x87_b_cond(2, special); // B.HS => 0 / subnormal / Inf / NaN
        dynasm!(self.code; .arch aarch64
            ; lsr x24, x23, 63
            ; lsl x24, x24, 15
            ; add x16, x16, 3, lsl 12
            ; add x16, x16, 0xc00
            ; orr x24, x24, x16
            ; lsl x17, x23, 11
            ; orr x23, x17, 0x8000_0000_0000_0000
            ; mov x16, xzr
            ; b =>commit
            ; =>special
            ; lsl x17, x23, 1
        );
        self.x87_cbnz(17, true, fallback);
        dynasm!(self.code; .arch aarch64
            ; lsr x24, x23, 48
            ; mov x23, xzr
            ; mov x16, 1
        );
    }

    fn x87_load_ext80(&mut self, fallback: DynamicLabel, commit: DynamicLabel) {
        let zero_check = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; and w16, w24, 0x7fff);
        self.x87_cbz(16, false, zero_check);
        dynasm!(self.code; .arch aarch64; add w17, w16, 1);
        self.x87_tbnz(17, 15, fallback); // exp == 0x7fff => Inf/NaN
        dynasm!(self.code; .arch aarch64
            ; mov x16, xzr
            ; b =>commit
            ; =>zero_check
        );
        self.x87_cbnz(23, true, fallback); // 80 位非规格化 => DE
        dynasm!(self.code; .arch aarch64; mov x16, 1);
    }

    fn x87_load_integer(&mut self, width: Width, commit: DynamicLabel) {
        match width {
            Width::Half => dynasm!(self.code; .arch aarch64; sxth x16, w23),
            Width::Word => dynasm!(self.code; .arch aarch64; sxtw x16, w23),
            _ => dynasm!(self.code; .arch aarch64; mov x16, x23),
        }
        let nonzero = self.code.new_dynamic_label();
        self.x87_cbnz(16, true, nonzero);
        dynasm!(self.code; .arch aarch64
            ; mov x23, xzr
            ; mov x24, xzr
            ; mov x16, 1
            ; b =>commit
            ; =>nonzero
            ; cmp x16, 0
            ; cneg x17, x16, lt
            ; lsr x24, x16, 63
            ; lsl x24, x24, 15
            ; clz x16, x17
            ; lsl x23, x17, x16
            ; mov w17, 16446
            ; sub w17, w17, w16
            ; orr w24, w24, w17
            ; mov x16, xzr
        );
    }
}
