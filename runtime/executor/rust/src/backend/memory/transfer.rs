//! 真正访存与成功后的结果/写回提交；每个中间点都能无重读地恢复。
mod soft_mmu;

use super::{
    Access, AddressMode, CompileError, Compiler, DMB_ISH, DMB_ISHLD, MemoryOperand, X64LoadOrder,
    X64StoreOrder, encode_ldapr, encode_ldapur, encode_stlr, encode_stlur,
};
use crate::{
    ir::*,
    recovery::{Binding, Location, Pc},
    source::Isa,
};
use dynasmrt::DynasmApi;

impl MemoryOperand {
    pub(super) fn encode(&self, target: u8, width: Width, opc: u32) -> u32 {
        let size = width.bits().trailing_zeros() - 3;
        self.fields | (size << 30) | (opc << 22) | u32::from(target)
    }
}

impl Compiler {
    pub(in crate::backend) fn load(
        &mut self,
        instruction: &Instruction,
        destination: Register,
        address: MemoryAddress,
        width: Width,
        extension: LoadExtension,
        ordering: Ordering,
    ) -> Result<(), CompileError> {
        let (opc, destination_width) = match (width, extension) {
            (_, LoadExtension::Zero) => (1, width),
            (_, LoadExtension::ZeroExtend(destination)) if destination.bits() > width.bits() => {
                (1, destination)
            }
            (Width::Byte | Width::Half | Width::Word, LoadExtension::Sign(Width::Double)) => {
                (2, Width::Double)
            }
            (Width::Byte | Width::Half, LoadExtension::Sign(Width::Word)) => (3, Width::Word),
            (Width::Byte, LoadExtension::Sign(Width::Half)) => (3, Width::Half),
            _ => return Err(CompileError::Unsupported("load extension")),
        };
        if self.is_soft_mmu(instruction.pc) {
            return self.load_soft_mmu(
                instruction,
                destination,
                address,
                width,
                extension,
                ordering,
                opc,
                destination_width,
            );
        }
        let x64_order = if ordering == Ordering::Acquire {
            X64LoadOrder::Plain
        } else {
            self.x64_load_order(instruction.pc)
        };
        let mode = if ordering == Ordering::Acquire {
            AddressMode::BaseOnly
        } else {
            match x64_order {
                X64LoadOrder::Plain | X64LoadOrder::HalfBarrier => AddressMode::General,
                X64LoadOrder::Lrcpc2 => AddressMode::UnscaledImm9,
                X64LoadOrder::Lrcpc1 => AddressMode::BaseOnly,
            }
        };
        let operand =
            self.mapped_address(address, width.bits() / 8, instruction, Access::Read, mode)?;
        let partial =
            self.isa.is_x86_family() && matches!(destination_width, Width::Byte | Width::Half);
        let lrcpc1_signed = x64_order == X64LoadOrder::Lrcpc1 && opc >= 2;
        let rebuilt = (!partial && !lrcpc1_signed)
            .then(|| self.x64_rebuilt_base(destination, address, &operand))
            .flatten();
        let mut fault_bindings = self.load_fault_bindings(&[destination], address, &operand)?;
        fault_bindings.extend(rebuilt);
        let fault_layout = self.access_layout(fault_bindings, &operand);
        let target = if lrcpc1_signed && !matches!(destination, Register::Zero) {
            17
        } else {
            self.load_target(destination, address, &operand, partial, rebuilt.is_some())
        };
        self.checkpoint(Pc::Guest(instruction.pc), fault_layout, true);
        self.emit_load_word(
            instruction,
            width,
            destination_width,
            opc,
            ordering,
            x64_order,
            &operand,
            target,
            fault_layout,
        );
        let mut bindings: Vec<_> = operand.committed_bindings().collect();
        if target == 17 {
            bindings.push(Self::load_result_binding(
                destination,
                destination_width,
                partial,
            )?);
        }
        self.memory_checkpoint(instruction, &bindings);
        if x64_order == X64LoadOrder::HalfBarrier {
            self.code.push_u32(DMB_ISHLD);
        }
        self.commit_base(instruction, &operand, &mut bindings)?;
        if target == 17 {
            self.write(destination, target, destination_width)?;
            self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
        }
        if ordering == Ordering::Plain
            && (matches!(destination, Register::Zero)
                || self.ordinary_a64_gpr(destination).is_some())
            && let Some(base) = operand.cached_base
            && self.hardware_register(destination) != Some(base)
        {
            self.a64_mapped_base = Some(base);
        }
        Ok(())
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "load emission combines decoded operand, width/extension, ordering, and fault layout"
    )]
    fn emit_load_word(
        &mut self,
        instruction: &Instruction,
        width: Width,
        destination_width: Width,
        opc: u32,
        ordering: Ordering,
        x64_order: X64LoadOrder,
        operand: &MemoryOperand,
        target: u8,
        fault_layout: u32,
    ) {
        if ordering == Ordering::Acquire {
            self.code.push_u32(
                0x08df_fc00
                    | ((width.bits().trailing_zeros() - 3) << 30)
                    | operand.base_field()
                    | u32::from(target),
            );
            return;
        }
        match x64_order {
            X64LoadOrder::Plain | X64LoadOrder::HalfBarrier => {
                self.code.push_u32(operand.encode(target, width, opc));
            }
            X64LoadOrder::Lrcpc2 => {
                self.code.push_u32(encode_ldapur(
                    width,
                    opc,
                    operand.simm9,
                    target,
                    operand.rn(),
                ));
            }
            X64LoadOrder::Lrcpc1 => {
                self.code
                    .push_u32(encode_ldapr(width, target, operand.rn()));
                if opc >= 2 && target != 31 {
                    self.checkpoint(Pc::Guest(instruction.pc), fault_layout, false);
                    self.emit_x64_sign_extend(width, destination_width, target);
                }
            }
        }
    }

    fn load_target(
        &self,
        destination: Register,
        address: MemoryAddress,
        operand: &MemoryOperand,
        partial: bool,
        rebuilt: bool,
    ) -> u8 {
        let (preserves_input, address_input) = match address {
            MemoryAddress::Offset(address) => (
                operand.native_base && address.base == Value::Register(destination)
                    || operand.native_index == Some(destination),
                address.base == Value::Register(destination)
                    || address.index.map(|index| index.register) == Some(destination),
            ),
            MemoryAddress::Indexed { base, .. } => (false, base == destination),
        };
        let a64_alias_safe = self.isa != Isa::A64
            || self.aliased(destination).is_none()
            || preserves_input
            || !address_input
            || (operand.original_base
                && match address {
                    MemoryAddress::Offset(address) => {
                        address.base == Value::Register(destination)
                            && address.index.map(|index| index.register) != Some(destination)
                    }
                    MemoryAddress::Indexed { base, .. } => base == destination,
                });
        // A64 Data Abort 可把非实际基址/索引的 load 目的置 UNKNOWN。x64 全宽目的
        // 在故障后整条重做时被完整覆盖，直接写入，只影响交给 guest 的故障现场（与
        // Box64 相同）；目的同时是地址输入时重做需要原值，仍经 scratch 提交，除非原值
        // 能从 Rn 重建（[`Self::x64_rebuilt_base`]）。8/16 位与高字节目的保留其余位，
        // 同样经 scratch。A64 驻留别名寄存器直接写硬件载体，仅在合成地址自覆盖时经 x17。
        match destination {
            Register::Gpr(_) => match self.hardware_register(destination) {
                Some(hw)
                    if !partial
                        && a64_alias_safe
                        && (!self.isa.is_x86_family()
                            || preserves_input
                            || rebuilt
                            || !address_input) =>
                {
                    hw
                }
                _ => 17,
            },
            Register::Zero => 31,
            _ => 17,
        }
    }

    /// x64 全宽 load 的目的就是基址、且 Rn 仍是 B + 基址（索引不是目的）时，故障处的
    /// 原基址等于 Rn 减窗口基址：目的直接作 Rt，即使 Data Abort 把它置为 UNKNOWN，
    /// 恢复也从 Rn 写回原值，不必先读 scratch 再复制。
    fn x64_rebuilt_base(
        &self,
        destination: Register,
        address: MemoryAddress,
        operand: &MemoryOperand,
    ) -> Option<Binding> {
        let MemoryAddress::Offset(address) = address else {
            return None;
        };
        (self.isa.is_x86_family()
            && operand.original_base
            && !operand.native_base
            && address.base == Value::Register(destination)
            && address.index.map(|index| index.register) != Some(destination))
        .then(|| Binding {
            register: destination,
            location: Location::GuestAddress((operand.base_field() >> 5) as u8),
        })
    }

    fn load_result_binding(
        destination: Register,
        width: Width,
        partial: bool,
    ) -> Result<Binding, CompileError> {
        let (register, location) = if partial {
            let (original, shift) = match destination {
                Register::Gpr(index @ 0..=15) => (index, 0),
                Register::HighByte(index @ 0..=3) if width == Width::Byte => (index, 8),
                _ => return Err(CompileError::Register),
            };
            (
                Register::Gpr(original),
                Location::Partial {
                    hardware: 17,
                    original,
                    shift,
                    width,
                },
            )
        } else {
            (destination, Location::Hardware(17))
        };
        Ok(Binding { register, location })
    }

    pub(in crate::backend) fn store(
        &mut self,
        instruction: &Instruction,
        source: Value,
        address: MemoryAddress,
        width: Width,
        ordering: Ordering,
    ) -> Result<(), CompileError> {
        if self.is_soft_mmu(instruction.pc) {
            return self.store_soft_mmu(instruction, source, address, width, ordering);
        }
        let x64_order = if ordering == Ordering::Release {
            X64StoreOrder::Plain
        } else {
            self.x64_store_order(instruction.pc)
        };
        let mode = if ordering == Ordering::Release {
            AddressMode::BaseOnly
        } else {
            match x64_order {
                X64StoreOrder::Plain | X64StoreOrder::HalfBarrier => AddressMode::General,
                X64StoreOrder::Lrcpc2 => AddressMode::UnscaledImm9,
                X64StoreOrder::Stlr => AddressMode::BaseOnly,
            }
        };
        let operand = self.mapped_address(
            address,
            width.bits() / 8,
            instruction,
            Access::Write(source),
            mode,
        )?;
        let source_value = source;
        let source = self.read(source, 17)?;
        let layout = self.access_layout(Vec::new(), &operand);
        if x64_order == X64StoreOrder::HalfBarrier {
            self.checkpoint(Pc::Guest(instruction.pc), layout, false);
            self.code.push_u32(DMB_ISH);
        }
        self.checkpoint(Pc::Guest(instruction.pc), layout, true);
        self.code.push_u32(if ordering == Ordering::Release {
            0x089f_fc00
                | ((width.bits().trailing_zeros() - 3) << 30)
                | operand.base_field()
                | u32::from(source)
        } else {
            match x64_order {
                X64StoreOrder::Plain | X64StoreOrder::HalfBarrier => {
                    operand.encode(source, width, 0)
                }
                X64StoreOrder::Lrcpc2 => encode_stlur(width, operand.simm9, source, operand.rn()),
                X64StoreOrder::Stlr => encode_stlr(width, source, operand.rn()),
            }
        });
        let mut bindings: Vec<_> = operand.committed_bindings().collect();
        self.memory_checkpoint(instruction, &bindings);
        self.commit_base(instruction, &operand, &mut bindings)?;
        let plain_source = matches!(
            source_value,
            Value::Register(Register::Zero) | Value::Immediate(0)
        ) || matches!(
            source_value,
            Value::Register(register) if self.ordinary_a64_gpr(register).is_some()
        );
        if ordering == Ordering::Plain && plain_source {
            self.a64_mapped_base = operand.cached_base;
        }
        Ok(())
    }

    pub(in crate::backend) fn prefetch(
        &mut self,
        instruction: &Instruction,
        address: Address,
        hint: u8,
    ) -> Result<(), CompileError> {
        if hint >= 32 {
            return Err(CompileError::Unsupported("prefetch hint"));
        }
        // Soft-MMU 模式下忽略非故障 PRFM/PRFUM 提示，避免无意义查表开销与误触发。
        if self.is_soft_mmu(instruction.pc) {
            return Ok(());
        }
        let operand = self.mapped_address(
            MemoryAddress::Offset(address),
            8,
            instruction,
            Access::Prefetch,
            AddressMode::General,
        )?;
        // PRFM/PRFUM 保留 hint；不是会读取数据或更新状态的 Load。
        self.code.push_u32(operand.encode(hint, Width::Double, 2));
        Ok(())
    }
}
