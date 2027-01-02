//! 指令之间 x64 延迟记录的写回与已知标志能否延续。
use super::*;

impl Compiler {
    /// 这些指令的未提交恢复点从 Frame.deferred 取指令开始时的记录
    /// （preserve_deferred 或原子完成记录），因此记录变化后先写回。
    pub(in crate::backend) fn x64_publish_deferred(&mut self, operation: &Operation) {
        // 内存 ALU 只有读改写在读取之前改写 x19/x20。
        if !self.x64_deferred_dirty
            || matches!(
                operation,
                Operation::Binary { destination, .. }
                    if *destination != Some(BinaryDestination::LeftMemory)
            )
            || matches!(
                operation,
                Operation::Vector(_)
                    | Operation::Vex { .. }
                    | Operation::VexMemory { .. }
                    | Operation::X64ZeroUpper { .. }
                    | Operation::SimdMemory { .. }
                    | Operation::Move { .. }
                    | Operation::Extend { .. }
                    | Operation::Address { .. }
                    | Operation::Load { .. }
                    | Operation::Store { .. }
                    | Operation::X64Push { .. }
                    | Operation::X64PushFlags { .. }
                    | Operation::X64Pop { .. }
                    | Operation::X64Leave { .. }
                    | Operation::X64Call { .. }
                    | Operation::X64Jump { .. }
                    | Operation::X64Return { .. }
                    | Operation::X64Set { .. }
                    | Operation::X64Cmov { .. }
                    | Operation::X64SignFill { .. }
                    | Operation::X64Byteswap { .. }
                    | Operation::Exit { .. }
                    | Operation::Pause
                    | Operation::Nop
            )
        {
            return;
        }
        let offset = Frame::DEFERRED as i32;
        dynasm!(self.code; .arch aarch64;
            stp x19, x20, [x28, offset];
            stp x21, x22, [x28, offset + 16]
        );
        self.x64_deferred_dirty = false;
    }

    /// 不改写 x19–x22 的 x64 操作；未列出的操作按可能写入新记录处理。
    /// 已知 NZCV 只能跨过不改写 NZCV 的指令延续。其余指令的发射器可以用 CMP、
    /// FCMP、CCMP 等临时改写 NZCV（例如浮点转换的范围修正），之后的条件改读延迟
    /// 记录；自身建立已知标志的运算（整数 Binary、32/64 位寄存器 NEG、UCOMIS/COMIS）在
    /// 发射时重新设置，NOT/INC/DEC 与内存形式在发射时清空。
    /// Jcc 在已知 NZCV 时只发射条件分支，转移路径的出口代码不在顺序后继上，所以
    /// `jg; jge` 一类的连续判断都读同一 NZCV；未知时它不建立已知标志。
    pub(in crate::backend) fn x64_keeps_nzcv(operation: &Operation) -> bool {
        matches!(
            operation,
            Operation::Binary {
                flags: Flags::X64,
                ..
            } | Operation::Exit {
                condition: Some(Condition::X64(_)),
                ..
            } | Operation::X64Unary { .. }
                | Operation::Vector(VectorOp::Compare { .. })
                | Operation::Vex {
                    operation: VectorOp::Compare { .. },
                    wide: false,
                }
                | Operation::Move { .. }
                | Operation::Extend { .. }
                | Operation::Address { .. }
                | Operation::Load { .. }
                | Operation::Store { .. }
                | Operation::SimdMemory { .. }
                | Operation::VexMemory { .. }
                | Operation::X64ZeroUpper { .. }
                | Operation::TlsRead { .. }
                | Operation::TlsWrite { .. }
                | Operation::Pause
                | Operation::Nop
                | Operation::X64Push { .. }
                | Operation::X64Pop { .. }
                | Operation::X64Set { .. }
                | Operation::X64Cmov { .. }
        )
    }

    pub(in crate::backend) fn x64_keeps_deferred(operation: &Operation) -> bool {
        !matches!(
            operation,
            Operation::Vector(VectorOp::Compare { .. } | VectorOp::Test { .. })
                | Operation::Vex {
                    operation: VectorOp::Compare { .. } | VectorOp::Test { .. },
                    ..
                }
        ) && matches!(
            operation,
            Operation::Vector(_)
                | Operation::Vex { .. }
                | Operation::VexMemory { .. }
                | Operation::X64ZeroUpper { .. }
                | Operation::SimdMemory { .. }
                | Operation::Move { .. }
                | Operation::Extend { .. }
                | Operation::Address { .. }
                | Operation::Load { .. }
                | Operation::Store { .. }
                | Operation::Pause
                | Operation::Nop
                | Operation::Exit { .. }
                | Operation::X64Push { .. }
                | Operation::X64PushFlags { .. }
                | Operation::X64Pop { .. }
                | Operation::X64Leave { .. }
                | Operation::X64Call { .. }
                | Operation::X64Jump { .. }
                | Operation::X64Return { .. }
                | Operation::X64Set { .. }
                | Operation::X64Cmov { .. }
                | Operation::X64DirectionFlag { .. }
                | Operation::X64Divide { .. }
                | Operation::X64SignFill { .. }
                | Operation::X64Byteswap { .. }
                | Operation::X64Movbe { .. }
                | Operation::X64ShiftX { .. }
                | Operation::X64Mulx { .. }
                | Operation::X64BitPermute { .. }
                | Operation::X64String { .. }
                | Operation::X64Xchg { .. }
                | Operation::X64Rdtscp
                | Operation::X64Clflush { .. }
                | Operation::X64Gather { .. }
                | Operation::X64Float16Pack { .. }
                | Operation::X86(
                    X86Operation::Loop { .. }
                        | X86Operation::PushAll { .. }
                        | X86Operation::PopAll { .. }
                        | X86Operation::Enter { .. }
                        | X86Operation::Xlat { .. }
                        | X86Operation::ReadSegment { .. }
                        | X86Operation::PushSegment { .. }
                        | X86Operation::WriteSegment { .. }
                        | X86Operation::PopSegment { .. },
                )
        )
    }

    /// 发射已规划融合的 x64 标志生产者，更新 `fused_compare_pc`、`fused_until` 与
    /// `fused_zero_branch`。
    pub(super) fn x64_emit_fused_producer(
        &mut self,
        instructions: &[Instruction],
        position: usize,
        consumer_pos: usize,
        fused_compare_pc: &mut Option<u64>,
        fused_until: &mut Option<usize>,
        fused_zero_branch: &mut Option<(usize, u8, bool, bool)>,
    ) -> Result<(), CompileError> {
        let instruction = &instructions[position];
        if Self::x64_nzcv_producer(&instruction.operation) {
            let rebuilt = self.x64_produce_nzcv(instruction)?;
            self.recovery_base = rebuilt;
            self.sync_recovery_base();
            *fused_until = Some(consumer_pos);
        } else if Self::x64_nzcv_unary(&instruction.operation) {
            let rebuilt = self.x64_unary_nzcv(instruction);
            self.recovery_base = rebuilt;
            self.sync_recovery_base();
            *fused_until = Some(consumer_pos);
        } else if Self::x64_nzcv_fp_compare(&instruction.operation) {
            if self.x64_fp_compare_nzcv(instruction)? {
                *fused_compare_pc = Some(instruction.pc);
                *fused_until = Some(consumer_pos);
            }
        } else if let Some((reg, wide, nonzero)) =
            Self::x64_zero_branch_fusion(instructions, position, consumer_pos)
        {
            self.x64_arm_compare_recovery(instruction, position, consumer_pos, fused_compare_pc);
            *fused_zero_branch = Some((consumer_pos, reg, wide, nonzero));
            *fused_until = Some(consumer_pos);
        } else if self.x64_compare_nzcv(instruction)? {
            self.x64_arm_compare_recovery(instruction, position, consumer_pos, fused_compare_pc);
            *fused_until = Some(consumer_pos);
        }
        Ok(())
    }

    fn x64_arm_compare_recovery(
        &mut self,
        instruction: &Instruction,
        position: usize,
        consumer_pos: usize,
        fused_compare_pc: &mut Option<u64>,
    ) {
        if consumer_pos == position + 1 {
            *fused_compare_pc = Some(instruction.pc);
        } else {
            self.recovery_base = Layout {
                complete_binary: Some(Box::new(Self::x64_compare_completion(
                    &instruction.operation,
                ))),
                ..Layout::default()
            };
            self.sync_recovery_base();
        }
    }

    pub(super) fn x64_emit_zero_branch(
        &mut self,
        instruction: &Instruction,
        reg: u8,
        wide: bool,
        nonzero: bool,
    ) -> Result<(), CompileError> {
        let Operation::Exit { kind, target, .. } = instruction.operation else {
            unreachable!("validated zero-branch fusion consumer");
        };
        let rewritten = Instruction {
            operation: Operation::Exit {
                kind,
                target,
                condition: Some(Condition::Zero {
                    register: Register::Gpr(reg),
                    width: if wide { Width::Double } else { Width::Word },
                    nonzero,
                }),
            },
            ..*instruction
        };
        self.emit(&rewritten)
    }

    /// 扫描本块指令涉及的 x86/x64 扩展状态特性位图（`Frame::X64_FEATURE_YMM` / `Frame::X64_FEATURE_X87`）。
    pub(super) fn x64_features(isa: Isa, instructions: &[Instruction]) -> u8 {
        if !isa.is_x86_family() {
            return 0;
        }
        const ALL: u8 = Frame::X64_FEATURE_YMM | Frame::X64_FEATURE_X87;
        let mut features = 0u8;
        for instruction in instructions {
            match instruction.operation {
                Operation::Vex { wide: true, .. }
                | Operation::Vex {
                    operation: VectorOp::Extract128 { .. },
                    ..
                }
                | Operation::VexMemory { wide: true, .. }
                | Operation::X64Gather { wide: true, .. }
                | Operation::X64Float16Pack { wide: true, .. } => {
                    features |= Frame::X64_FEATURE_YMM;
                }
                Operation::X87(_)
                | Operation::Mmx(_)
                | Operation::X64FxState { .. }
                | Operation::X64FpControl { .. }
                | Operation::X64FpStatus { .. }
                | Operation::X64FpInit => {
                    features |= Frame::X64_FEATURE_X87;
                }
                Operation::X64XState { .. } => {
                    features |= ALL;
                }
                _ => {}
            }
            if features == ALL {
                break;
            }
        }
        features
    }
}
