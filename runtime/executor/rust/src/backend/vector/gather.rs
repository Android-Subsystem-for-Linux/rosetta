//! AVX2 VSIB Gather（8 条指令）：逐 lane 实时提交 destination 并清零对应 mask lane，
//! 精确支持 4 KiB 直访与 16 KiB Soft-MMU 缺页重启及异步信号幂等恢复。
use super::*;
use dynasmrt::DynasmLabelApi;

#[derive(Clone, Copy)]
struct GatherShape {
    destination: u8,
    mask: u8,
    index: u8,
    base: Value,
    displacement: i64,
    scale: u8,
    address_width: AddressWidth,
    segment: Option<Tls>,
    index_width: Width,
    element_width: Width,
    elem_simd: SimdWidth,
    elem_size: u8,
    data_per_half: u8,
    idx_per_half: u8,
    lanes: u8,
    wide: bool,
    data_wide: bool,
}

impl GatherShape {
    fn from_operation(operation: &Operation) -> Result<Self, CompileError> {
        let &Operation::X64Gather {
            destination,
            mask,
            index,
            base,
            displacement,
            scale,
            address_width,
            segment,
            index_width,
            element_width,
            wide,
        } = operation
        else {
            return Err(CompileError::Unsupported("gather operation"));
        };
        if !matches!(index_width, Width::Word | Width::Double)
            || !matches!(element_width, Width::Word | Width::Double)
            || scale > 3
        {
            return Err(CompileError::Unsupported("gather width/scale"));
        }
        let data_wide = wide && !(index_width == Width::Double && element_width == Width::Word);
        let lanes = match (index_width, element_width, wide) {
            (Width::Word, Width::Word, false) => 4,
            (Width::Word, Width::Word, true) => 8,
            (Width::Word, Width::Double, false)
            | (Width::Double, Width::Word, false)
            | (Width::Double, Width::Double, false) => 2,
            _ => 4,
        };
        let (elem_simd, elem_size) = if element_width == Width::Word {
            (SimdWidth::Word, 2)
        } else {
            (SimdWidth::Double, 3)
        };
        Ok(Self {
            destination,
            mask,
            index,
            base,
            displacement,
            scale,
            address_width,
            segment,
            index_width,
            element_width,
            elem_simd,
            elem_size,
            data_per_half: 16 / elem_simd.bytes(),
            idx_per_half: 16 / (index_width.bits() / 8),
            lanes,
            wide,
            data_wide,
        })
    }
}

impl Compiler {
    pub(in crate::backend) fn x64_gather(
        &mut self,
        instruction: &Instruction,
    ) -> Result<(), CompileError> {
        if !self.isa.is_x86_family() {
            return Err(CompileError::Unsupported("gather requires x86/x64 source"));
        }
        let shape = GatherShape::from_operation(&instruction.operation)?;
        self.vector_index(shape.destination)?;
        self.vector_index(shape.mask)?;
        self.vector_index(shape.index)?;
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        if !shape.data_wide {
            // Intel SDM：非宽目的（128 位或 VGATHERQPS/VPGATHERQD）的未用高半 mask 在访存前即清零。
            self.vector_zero(16);
            self.vector_frame_access(16, 16 + shape.mask, false);
            if shape.index_width == Width::Double
                && shape.element_width == Width::Word
                && !shape.wide
            {
                self.vector_move(shape.mask, shape.mask, SimdWidth::Double)?;
            }
        }
        for lane in 0..shape.lanes {
            self.gather_emit_lane(instruction, shape, lane)?;
        }
        // 所有激活 lane 完成：清零整个 mask 及 destination 未使用的上部位。
        self.vector_zero(u32::from(shape.mask));
        self.vector_zero(16);
        if shape.data_wide {
            self.vector_frame_access(16, 16 + shape.mask, false);
        }
        if shape.index_width == Width::Double && shape.element_width == Width::Word && !shape.wide {
            // 128 位 VGATHERQPS/VPGATHERQD 仅 2 个 32 位元素，清零 [127:64] 与 [255:128]。
            self.vector_move(shape.destination, shape.destination, SimdWidth::Double)?;
        }
        if !shape.data_wide {
            self.vector_frame_access(16, 16 + shape.destination, false);
        }
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
        Ok(())
    }

    fn gather_emit_lane(
        &mut self,
        instruction: &Instruction,
        s: GatherShape,
        lane: u8,
    ) -> Result<(), CompileError> {
        let data_high = lane >= s.data_per_half;
        let data_sub = lane % s.data_per_half;
        let idx_high = lane >= s.idx_per_half;
        let idx_sub = lane % s.idx_per_half;
        let skip = self.code.new_dynamic_label();
        let mask_reg = if data_high {
            self.vector_frame_access(18, 16 + s.mask, true);
            18
        } else {
            s.mask
        };
        if s.element_width == Width::Word {
            self.vector_umov(17, mask_reg, data_sub, Width::Word);
            dynasm!(self.code; .arch aarch64; tbz w17, 31, =>skip);
        } else {
            self.vector_umov(17, mask_reg, data_sub, Width::Double);
            dynasm!(self.code; .arch aarch64; tbz x17, 63, =>skip);
        }

        let idx_reg = if idx_high {
            self.vector_frame_access(19, 16 + s.index, true);
            19
        } else {
            s.index
        };
        if s.index_width == Width::Word {
            self.vector_smov_s64(23, idx_reg, idx_sub);
        } else {
            self.vector_umov(23, idx_reg, idx_sub, Width::Double);
        }

        self.gather_lane_address(s.base, s.displacement, s.scale, s.address_width, s.segment)?;
        if !self.is_soft_mmu(instruction.pc) {
            dynasm!(self.code; .arch aarch64; add x16, x27, x16);
        }
        self.vector_load(instruction, s.elem_simd, VectorAccess::MAPPED);

        // 访存成功后立刻提交该 lane，随后（无论本 lane 是否启用）按序清零对应 mask lane，
        // 确保后续 lane 缺页时 ucontext 与重启现场均符合 Intel SDM 与原生 x86 行为。
        if data_high {
            self.vector_frame_access(17, 16 + s.destination, true);
            self.vector_insert(17, data_sub, 16, 0, s.elem_size);
            self.vector_frame_access(17, 16 + s.destination, false);
            self.code.dynamic_label(skip);
            self.vector_frame_access(18, 16 + s.mask, true);
            self.vector_insert_general_lane(18, data_sub, s.element_width, 31);
            self.vector_frame_access(18, 16 + s.mask, false);
        } else {
            self.vector_insert(s.destination, data_sub, 16, 0, s.elem_size);
            self.code.dynamic_label(skip);
            self.vector_insert_general_lane(s.mask, data_sub, s.element_width, 31);
        }
        Ok(())
    }

    /// 计算单 lane 的 guest 线性地址到 `x16`（`x23` 为已符号扩展的 64 位索引）。
    fn gather_lane_address(
        &mut self,
        base: Value,
        displacement: i64,
        scale: u8,
        address_width: AddressWidth,
        segment: Option<Tls>,
    ) -> Result<(), CompileError> {
        match base {
            Value::Immediate(0) => dynasm!(self.code; .arch aarch64; mov x16, xzr),
            Value::Immediate(value) => {
                self.rebase_safe = false;
                self.constant(16, value);
            }
            Value::GuestPc(pc) => self.guest_constant(16, pc),
            Value::Register(reg) => {
                let hw = self.read(Value::Register(reg), 16)?;
                if hw != 16 {
                    dynasm!(self.code; .arch aarch64; mov x16, X(hw));
                }
            }
        }
        // ADD X16, X16, X23, LSL #scale
        self.code
            .push_u32(0x8b00_0000 | (23 << 16) | (u32::from(scale) << 10) | (16 << 5) | 16);
        if displacement != 0 {
            self.constant(17, displacement as u64);
            dynasm!(self.code; .arch aarch64; add x16, x16, x17);
        }
        match address_width {
            AddressWidth::Bits32 => dynasm!(self.code; .arch aarch64; mov w16, w16),
            AddressWidth::Bits16 => dynasm!(self.code; .arch aarch64; and w16, w16, 0xffff),
            AddressWidth::Bits64 => {}
        }
        if let Some(slot) = segment {
            let tls = self.read_tls(slot, 17);
            if self.isa == Isa::X86 {
                dynasm!(self.code; .arch aarch64; add w16, W(tls), w16);
            } else {
                dynasm!(self.code; .arch aarch64; add x16, X(tls), x16);
            }
        }
        Ok(())
    }

    /// `UMOV Wd/Xd, Vn.{S,D}[lane]`（Word: `0x0e04_3c00`, Double: `0x4e08_3c00`）。
    fn vector_umov(&mut self, dst: u8, src: u8, lane: u8, width: Width) {
        let (base, shift) = match width {
            Width::Word => (0x0e04_3c00u32, 19u32),
            Width::Double => (0x4e08_3c00u32, 20u32),
            _ => unreachable!(),
        };
        self.code
            .push_u32(base | (u32::from(lane) << shift) | (u32::from(src) << 5) | u32::from(dst));
    }

    /// `SMOV Xd, Vn.S[lane]`（64 位符号扩展：`0x4e04_2c00 | (lane << 19) | (src << 5) | dst`）。
    fn vector_smov_s64(&mut self, dst: u8, src: u8, lane: u8) {
        self.code.push_u32(
            0x4e04_2c00 | (u32::from(lane) << 19) | (u32::from(src) << 5) | u32::from(dst),
        );
    }
}
