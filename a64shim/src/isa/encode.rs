//! dynasm 的类型化发射面。只生成字节,可执行映射属于 arena::mem。
#![forbid(unsafe_code)]

use super::{Base, Reg};
use dynasm::dynasm;
use dynasmrt::{DynamicLabel, DynasmApi, DynasmLabelApi, VecAssembler, aarch64::Aarch64Relocation};

#[derive(Clone, Copy, Debug)]
pub struct Label(DynamicLabel);

#[derive(Debug, thiserror::Error)]
pub enum EncodeError {
    #[error("A64 标签或重定位无法解析: {0}")]
    Relocation(String),
    #[error("A64 发射物不是完整的四字节指令流")]
    Alignment,
}

pub struct Encoder {
    code: VecAssembler<Aarch64Relocation>,
}

impl Default for Encoder {
    fn default() -> Self {
        Self::new()
    }
}

#[expect(
    clippy::useless_conversion,
    reason = "dynasm emits register conversions; its X(reg) syntax must remain intact"
)]
impl Encoder {
    pub fn new() -> Self {
        Self {
            code: VecAssembler::new(0),
        }
    }
    pub fn offset(&self) -> usize {
        self.code.offset().0
    }
    pub fn label(&mut self) -> Label {
        Label(self.code.new_dynamic_label())
    }
    pub fn bind(&mut self, label: Label) {
        self.code.dynamic_label(label.0);
    }
    pub fn raw(&mut self, word: u32) {
        self.code.push_u32(word);
    }
    pub fn data(&mut self, value: u64) {
        self.code.push_u64(value);
    }
    pub fn align(&mut self, alignment: usize) {
        self.code.align(alignment, 0);
    }

    pub fn nop(&mut self) {
        dynasm!(self.code; .arch aarch64; nop);
    }
    pub fn bti(&mut self) {
        dynasm!(self.code; .arch aarch64; hint 38);
    }
    pub fn branch(&mut self, label: Label) {
        let l = label.0;
        dynasm!(self.code; .arch aarch64; b =>l);
    }
    pub fn branch_register(&mut self, reg: Reg) {
        let r = reg.index();
        dynasm!(self.code; .arch aarch64; br X(r));
    }
    pub fn call_register(&mut self, reg: Reg) {
        let r = reg.index();
        dynasm!(self.code; .arch aarch64; blr X(r));
    }
    pub fn ret(&mut self) {
        dynasm!(self.code; .arch aarch64; ret);
    }
    /// 以 RET 而不是 BR 离开:宿主返回栈按配对的 BL 预测目标。
    pub fn return_register(&mut self, reg: Reg) {
        let r = reg.index();
        dynasm!(self.code; .arch aarch64; ret X(r));
    }
    /// BL 到同一发射物内的标签,宿主返回栈压入下一条指令。
    pub fn call(&mut self, label: Label) {
        let l = label.0;
        dynasm!(self.code; .arch aarch64; bl =>l);
    }
    pub fn address(&mut self, rd: Reg, label: Label) {
        let d = rd.index();
        let l = label.0;
        dynasm!(self.code; .arch aarch64; adr X(d), =>l);
    }
    /// rd = rn + pages * 4096,用于寻址 EngineTlb 中按页对齐的表。
    pub fn add_pages(&mut self, rd: Reg, rn: Reg, pages: u32) {
        assert!(pages < 4096, "页偏移超出 ADD 立即数");
        let d = rd.index();
        let n = rn.index();
        dynasm!(self.code; .arch aarch64; add XSP(d), XSP(n), pages, LSL 12);
    }

    pub fn condition(&mut self, condition: u8, label: Label) {
        let l = label.0;
        match condition {
            0 => dynasm!(self.code; .arch aarch64; b.eq =>l),
            1 => dynasm!(self.code; .arch aarch64; b.ne =>l),
            2 => dynasm!(self.code; .arch aarch64; b.hs =>l),
            3 => dynasm!(self.code; .arch aarch64; b.lo =>l),
            4 => dynasm!(self.code; .arch aarch64; b.mi =>l),
            5 => dynasm!(self.code; .arch aarch64; b.pl =>l),
            6 => dynasm!(self.code; .arch aarch64; b.vs =>l),
            7 => dynasm!(self.code; .arch aarch64; b.vc =>l),
            8 => dynasm!(self.code; .arch aarch64; b.hi =>l),
            9 => dynasm!(self.code; .arch aarch64; b.ls =>l),
            10 => dynasm!(self.code; .arch aarch64; b.ge =>l),
            11 => dynasm!(self.code; .arch aarch64; b.lt =>l),
            12 => dynasm!(self.code; .arch aarch64; b.gt =>l),
            13 => dynasm!(self.code; .arch aarch64; b.le =>l),
            14 | 15 => self.branch(label),
            _ => unreachable!("条件码只能来自四位 A64 字段"),
        }
    }

    pub fn zero(&mut self, reg: Reg, wide: bool, nonzero: bool, label: Label) {
        let r = reg.index();
        let l = label.0;
        match (wide, nonzero) {
            (true, false) => dynasm!(self.code; .arch aarch64; cbz X(r), =>l),
            (true, true) => dynasm!(self.code; .arch aarch64; cbnz X(r), =>l),
            (false, false) => dynasm!(self.code; .arch aarch64; cbz W(r), =>l),
            (false, true) => dynasm!(self.code; .arch aarch64; cbnz W(r), =>l),
        }
    }

    pub fn bit(&mut self, reg: Reg, bit: u8, nonzero: bool, label: Label) {
        let r = reg.index();
        let l = label.0;
        let bit = u32::from(bit);
        if nonzero {
            dynasm!(self.code; .arch aarch64; tbnz X(r), bit, =>l);
        } else {
            dynasm!(self.code; .arch aarch64; tbz X(r), bit, =>l);
        }
    }

    pub fn literal(&mut self, reg: Reg, label: Label) {
        let r = reg.index();
        let l = label.0;
        dynasm!(self.code; .arch aarch64; ldr X(r), =>l);
    }

    pub fn mov(&mut self, rd: Reg, rn: Reg) {
        let d = rd.index();
        let n = rn.index();
        dynasm!(self.code; .arch aarch64; mov X(d), X(n));
    }

    pub fn add(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        let d = rd.index();
        let n = rn.index();
        let m = rm.index();
        dynasm!(self.code; .arch aarch64; add X(d), X(n), X(m));
    }

    pub fn xor(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        let d = rd.index();
        let n = rn.index();
        let m = rm.index();
        dynasm!(self.code; .arch aarch64; eor X(d), X(n), X(m));
    }

    pub fn sub(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        let d = rd.index();
        let n = rn.index();
        let m = rm.index();
        dynasm!(self.code; .arch aarch64; sub X(d), X(n), X(m));
    }

    pub fn sub_sp(&mut self, rd: Reg, rm: Reg) {
        let d = rd.index();
        let m = rm.index();
        dynasm!(self.code; .arch aarch64; sub XSP(d), sp, X(m), UXTX 0);
    }

    pub fn small(&mut self, rd: Reg, value: u32) {
        let d = rd.index();
        dynasm!(self.code; .arch aarch64; movz X(d), value);
    }
    pub fn acquire64(&mut self, rt: Reg, rn: Reg) {
        let t = rt.index();
        let n = rn.index();
        dynasm!(self.code; .arch aarch64; ldar X(t), [X(n)]);
    }
    pub fn load_pair64(&mut self, first: Reg, second: Reg, base: Reg, offset: u32) {
        assert!(
            offset.is_multiple_of(8) && offset <= 504,
            "成对读取偏移无效"
        );
        let a = first.index();
        let b = second.index();
        let n = base.index();
        let displacement = offset as i32;
        dynasm!(self.code; .arch aarch64; ldp X(a), X(b), [X(n), displacement]);
    }

    pub fn store_pair64(&mut self, first: Reg, second: Reg, base: Reg, offset: u32) {
        assert!(
            offset.is_multiple_of(8) && offset <= 504,
            "成对写入偏移无效"
        );
        let a = first.index();
        let b = second.index();
        let n = base.index();
        let displacement = offset as i32;
        dynasm!(self.code; .arch aarch64; stp X(a), X(b), [X(n), displacement]);
    }

    pub fn shift_right(&mut self, rd: Reg, rn: Reg, amount: u32) {
        let d = rd.index();
        let n = rn.index();
        dynasm!(self.code; .arch aarch64; lsr X(d), X(n), amount);
    }
    pub fn extract(&mut self, rd: Reg, rn: Reg, low: u32, width: u32) {
        let d = rd.index();
        let n = rn.index();
        dynasm!(self.code; .arch aarch64; ubfx X(d), X(n), low, width);
    }
    pub fn add_shift(&mut self, rd: Reg, rn: Reg, rm: Reg, shift: u32) {
        let d = rd.index();
        let n = rn.index();
        let m = rm.index();
        dynasm!(self.code; .arch aarch64; add X(d), X(n), X(m), lsl shift);
    }
    pub fn authenticate(&mut self, rd: Reg, modifier: Option<Reg>, key_b: bool) {
        let d = rd.index();
        match (modifier, key_b) {
            (Some(r), false) => {
                let n = r.index();
                dynasm!(self.code; .arch aarch64; autia X(d), XSP(n));
            }
            (Some(r), true) => {
                let n = r.index();
                dynasm!(self.code; .arch aarch64; autib X(d), XSP(n));
            }
            (None, false) => dynasm!(self.code; .arch aarch64; autiza X(d)),
            (None, true) => dynasm!(self.code; .arch aarch64; autizb X(d)),
        }
    }

    pub fn add_immediate(&mut self, rd: Base, rn: Base, value: u32) {
        let d = rd.index();
        let n = rn.index();
        dynasm!(self.code; .arch aarch64; add XSP(d), XSP(n), value);
    }

    pub fn sub_immediate(&mut self, rd: Base, rn: Base, value: u32) {
        let d = rd.index();
        let n = rn.index();
        dynasm!(self.code; .arch aarch64; sub XSP(d), XSP(n), value);
    }

    pub fn vector_from_gpr(&mut self, vector: u8, lane: u8, reg: Reg) {
        let v = vector;
        let i = u32::from(lane);
        let r = reg.index();
        dynasm!(self.code; .arch aarch64; ins V(v).d[i], X(r));
    }
    pub fn vector_to_gpr(&mut self, reg: Reg, vector: u8, lane: u8) {
        let v = vector;
        let i = u32::from(lane);
        let r = reg.index();
        dynasm!(self.code; .arch aarch64; umov X(r), V(v).d[i]);
    }
    pub fn store_vector(&mut self, vector: u8, base: Reg, offset: u32) {
        let v = vector;
        let n = base.index();
        dynasm!(self.code; .arch aarch64; str Q(v), [X(n), offset]);
    }
    pub fn load_vector(&mut self, vector: u8, base: Reg, offset: u32) {
        let v = vector;
        let n = base.index();
        dynasm!(self.code; .arch aarch64; ldr Q(v), [X(n), offset]);
    }

    pub fn load64(&mut self, rt: Reg, rn: Base, offset: u32) {
        let t = rt.index();
        let n = rn.index();
        dynasm!(self.code; .arch aarch64; ldr X(t), [XSP(n), offset]);
    }

    pub fn load64_indexed(&mut self, rt: Reg, base: Reg, index: Reg) {
        let t = rt.index();
        let n = base.index();
        let m = index.index();
        dynasm!(self.code; .arch aarch64; ldr X(t), [X(n), X(m)]);
    }

    pub fn store64(&mut self, rt: Reg, rn: Base, offset: u32) {
        let t = rt.index();
        let n = rn.index();
        dynasm!(self.code; .arch aarch64; str X(t), [XSP(n), offset]);
    }

    pub fn load32(&mut self, rt: Reg, rn: Base, offset: u32) {
        let t = rt.index();
        let n = rn.index();
        dynasm!(self.code; .arch aarch64; ldr W(t), [XSP(n), offset]);
    }

    pub fn store32(&mut self, rt: Reg, rn: Base, offset: u32) {
        let t = rt.index();
        let n = rn.index();
        dynasm!(self.code; .arch aarch64; str W(t), [XSP(n), offset]);
    }

    pub fn push(&mut self, first: Reg, second: Reg) {
        let a = first.index();
        let b = second.index();
        dynasm!(self.code; .arch aarch64; stp X(a), X(b), [sp, -16]!);
    }

    pub fn pop(&mut self, first: Reg, second: Reg) {
        let a = first.index();
        let b = second.index();
        dynasm!(self.code; .arch aarch64; ldp X(a), X(b), [sp], 16);
    }

    pub fn read_tls(&mut self, rd: Reg) {
        let d = rd.index();
        dynasm!(self.code; .arch aarch64; mrs X(d), 0x5e82);
    }
    pub fn read_flags(&mut self, rd: Reg) {
        let d = rd.index();
        dynasm!(self.code; .arch aarch64; mrs X(d), 0x5a10);
    }
    pub fn write_flags(&mut self, rn: Reg) {
        let n = rn.index();
        dynasm!(self.code; .arch aarch64; msr 0x5a10, X(n));
    }
    pub fn trap(&mut self, immediate: u32) {
        dynasm!(self.code; .arch aarch64; brk immediate);
    }

    pub fn finish(self) -> Result<Vec<u32>, EncodeError> {
        let bytes = self
            .code
            .finalize()
            .map_err(|e| EncodeError::Relocation(e.to_string()))?;
        if bytes.len() % 4 != 0 {
            return Err(EncodeError::Alignment);
        }
        Ok(bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| u32::from_le_bytes(*b))
            .collect())
    }
}
