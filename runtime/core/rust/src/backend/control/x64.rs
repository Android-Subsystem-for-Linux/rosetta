//! x64 near 控制转移：完整目标与精确提交，CALL/RET 使用真实 guest 栈。
mod atomic;
pub(in crate::backend) use atomic::AtomicResume;
mod bit_test;
mod bitcount;
mod bmi;
mod byteswap;
mod carry;
mod cmpxchg16b;
mod cmpxchg8b;
mod commit;
mod compare_string;
mod cpuid;
mod crc32;
mod direction;
mod divide;
mod double_shift;
mod fx;
mod helper;
mod memory;
mod mmx;
mod multiply;
mod mulx;
mod permute;
mod rotate;
mod select;
mod shift;
mod shiftx;
mod signfill;
mod stack;
mod string;
mod string_compare;
mod tsc;
mod unary;
mod x87;
mod xsave;
use crate::{
    backend::{
        CompileError, Compiler,
        control::{ExitTarget, PendingTransfer},
    },
    ir::*,
    recovery::{Binding, Layout, Location, Pc},
    source::Isa,
    state::Frame,
};
use dynasm::dynasm;
use dynasmrt::{DynamicLabel, DynasmApi, DynasmLabelApi};

impl Compiler {
    pub(in crate::backend) fn x64_jump(
        &mut self,
        instruction: &Instruction,
        target: Operand,
    ) -> Result<(), CompileError> {
        let target = self.x64_folded_target(target);
        if let Operand::Value(Value::Immediate(address)) = target {
            let canonical = self
                .x64_address_width
                .expect("validated x64 target")
                .is_canonical(address);
            if canonical
                && self.native.is_some()
                && let Some(bridge) = self.reads.bridge().filter(|bridge| bridge.pc == address)
            {
                self.emit_bridge_direct(Pc::Guest(instruction.pc), bridge);
                return Ok(());
            }
            return self.exit(
                if canonical {
                    ExitKind::Jump
                } else {
                    ExitKind::X64GeneralProtection
                },
                Value::Immediate(if canonical { address } else { instruction.pc }),
                instruction.length,
            );
        }
        let Some(register) = self.x64_capture_target(instruction, target)? else {
            return Ok(());
        };
        let fault = self.x64_fault_label(instruction, ExitKind::X64GeneralProtection);
        self.exit_saved(
            ExitKind::Jump,
            instruction.length,
            ExitTarget::Register(register),
            Some(PendingTransfer {
                pc: instruction.pc,
                fault,
                pop: 0,
            }),
        );
        Ok(())
    }

    pub(in crate::backend) fn x64_call(
        &mut self,
        instruction: &Instruction,
        target: Operand,
    ) -> Result<(), CompileError> {
        if self.isa != Isa::X64 {
            return Err(CompileError::Unsupported("x64 CALL in non-x64 source"));
        }
        let width = self.x64_address_width.expect("validated x64 target");
        let target = match self.x64_folded_target(target) {
            Operand::Value(Value::Immediate(address)) if !width.is_canonical(address) => {
                return self.exit(
                    ExitKind::X64GeneralProtection,
                    Value::Immediate(instruction.pc),
                    instruction.length,
                );
            }
            Operand::Value(Value::Immediate(address)) => ExitTarget::Constant(address),
            target => {
                let Some(register) = self.x64_capture_target(instruction, target)? else {
                    return Ok(());
                };
                // 压栈是可见副作用，非规范目标必须在它之前报告 #GP。
                let fault = self.x64_fault_label(instruction, ExitKind::X64GeneralProtection);
                self.x64_canonical_register(register, fault);
                ExitTarget::Register(register)
            }
        };
        self.guest_constant(17, instruction.next_pc());
        dynasm!(self.code; .arch aarch64; sub x4, x4, 8);
        let layout = self.layout(Layout {
            bindings: [Binding {
                register: Register::Gpr(4),
                location: Location::Displaced {
                    hardware: 4,
                    delta: 8,
                },
            }]
            .into(),
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), layout, true);
        // 压栈 store 是 CALL 的提交点；之后按转移目标恢复。
        dynasm!(self.code; .arch aarch64; str x17, [x27, x4]);
        self.checkpoint(target.point(), 0, false);
        self.exit_saved(ExitKind::Call, instruction.length, target, None);
        Ok(())
    }

    /// 来源折叠了常数内存目标的 8 字节时（见 [`crate::source::Reads`]），目标就是读到的值，
    /// 不再访存。
    fn x64_folded_target(&mut self, target: Operand) -> Operand {
        if let Operand::Memory(address) = target
            && let Some((address, _)) = address.constant()
            && let Some(value) = self.reads.u64_at(address)
        {
            // 值是 guest 数据，不随产物的 guest PC 平移。
            self.rebase_safe = false;
            return Operand::Value(Value::Immediate(value));
        }
        target
    }

    /// 动态目标所在的原生寄存器：guest GPR 本身（出口不改写它），或捕获到 x23。
    /// CALL RSP 的目标是压栈前的旧 x4，也须捕获。None 表示常数地址已发射必然
    /// 发生的原指令异常。
    fn x64_capture_target(
        &mut self,
        instruction: &Instruction,
        target: Operand,
    ) -> Result<Option<u8>, CompileError> {
        match target {
            Operand::Value(value) => {
                let register = self.read(value, 23)?;
                if matches!(register, 0..=3 | 5..=15 | 23) {
                    return Ok(Some(register));
                }
                self.code
                    .push_u32(0xaa00_03f7 | (u32::from(register) << 16)); // MOV X23, Xn
            }
            Operand::Memory(address) => {
                if self.x64_constant_fault(instruction, address, 8)? {
                    return Ok(None);
                }
                // 与普通内存源操作数相同的最短寻址（常数地址为 `[X27, X16]`）。x23 不是
                // guest 状态：真实 abort 后无论其值如何都从原指令重来。
                self.x64_load_source(instruction, address, Width::Double, 23)?;
            }
        }
        Ok(Some(23))
    }

    pub(in crate::backend) fn x64_return(
        &mut self,
        instruction: &Instruction,
        pop_bytes: u16,
    ) -> Result<(), CompileError> {
        if self.isa != Isa::X64 {
            return Err(CompileError::Unsupported("x64 RET in non-x64 source"));
        }
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        dynasm!(self.code; .arch aarch64; ldr x23, [x27, x4]);
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        let fault = self.x64_fault_label(instruction, ExitKind::X64GeneralProtection);
        self.exit_saved(
            ExitKind::Return,
            instruction.length,
            ExitTarget::Register(23),
            Some(PendingTransfer {
                pc: instruction.pc,
                fault,
                pop: u32::from(pop_bytes) + 8,
            }),
        );
        Ok(())
    }

    fn preserve_deferred_layout(&mut self) -> u32 {
        self.layout(Layout {
            preserve_deferred: true,
            ..Layout::default()
        })
    }

    #[expect(
        clippy::useless_conversion,
        reason = "dynasm dynamic register operands generate conversions"
    )]
    fn emit_load(&mut self, width: Width, dst: u8, base: u8) {
        match width {
            Width::Byte => dynasm!(self.code; .arch aarch64; ldrb W(dst), [X(base)]),
            Width::Half => dynasm!(self.code; .arch aarch64; ldrh W(dst), [X(base)]),
            Width::Word => dynasm!(self.code; .arch aarch64; ldr W(dst), [X(base)]),
            Width::Double => dynasm!(self.code; .arch aarch64; ldr X(dst), [X(base)]),
        }
    }

    #[expect(
        clippy::useless_conversion,
        reason = "dynasm dynamic register operands generate conversions"
    )]
    fn emit_store(&mut self, width: Width, src: u8, base: u8) {
        match width {
            Width::Byte => dynasm!(self.code; .arch aarch64; strb W(src), [X(base)]),
            Width::Half => dynasm!(self.code; .arch aarch64; strh W(src), [X(base)]),
            Width::Word => dynasm!(self.code; .arch aarch64; str W(src), [X(base)]),
            Width::Double => dynasm!(self.code; .arch aarch64; str X(src), [X(base)]),
        }
    }

    pub(in crate::backend) fn x64_fault_label(
        &mut self,
        instruction: &Instruction,
        kind: ExitKind,
    ) -> DynamicLabel {
        self.x64_fault_label_at(instruction.pc, instruction.length, kind)
    }

    pub(in crate::backend::control::x64) fn x64_fault_label_at(
        &mut self,
        pc: u64,
        length: u8,
        kind: ExitKind,
    ) -> DynamicLabel {
        if let Some((label, ..)) = self.x64_faults.iter().find(|(_, entry, _, fault, layout)| {
            *entry == pc && *fault == kind && *layout == self.active_layout
        }) {
            return *label;
        }
        let label = self.code.new_dynamic_label();
        self.x64_faults
            .push((label, pc, length, kind, self.active_layout));
        label
    }

    pub(in crate::backend) fn finish_x64_faults(&mut self) -> Result<(), CompileError> {
        for (label, pc, length, layout_id) in std::mem::take(&mut self.x87_fault_dispatches) {
            self.checkpoint(Pc::Guest(pc), layout_id, false);
            self.code.dynamic_label(label);
            self.x87_dispatch_fault_bits(pc, length, 23, true);
        }
        for (label, pc, length, kind, layout_id) in std::mem::take(&mut self.x64_faults) {
            let (fault_flags, fpcr, saved_vectors) = self
                .layouts
                .iter()
                .find_map(|(layout, &id)| {
                    (id == layout_id).then_some((
                        layout.fault_flags,
                        layout.fpcr,
                        layout.saved_vectors,
                    ))
                })
                .expect("fault label has a published recovery layout");
            self.checkpoint(Pc::Guest(pc), layout_id, false);
            self.code.dynamic_label(label);
            if let Some(register) = fault_flags {
                self.store64(register, Frame::FLAGS);
                for register in 19..23 {
                    self.load64(register, Frame::DEFERRED + u32::from(register - 19) * 8);
                }
                self.checkpoint(Pc::Guest(pc), 0, false);
            }
            if let Some(location) = fpcr {
                let Location::Hardware(register) = location else {
                    return Err(CompileError::Unsupported("x64 fault FPCR location"));
                };
                self.code.push_u32(0xd51b_4400 | u32::from(register));
            }
            for index in 0..32u8 {
                if saved_vectors & (1 << index) != 0 {
                    self.vector_frame_access(index, index, true);
                }
            }
            self.exit(kind, Value::Immediate(pc), length)?;
        }
        Ok(())
    }
}
