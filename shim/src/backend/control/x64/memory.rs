//! x64 多副作用栈操作共用的地址、范围与跨页写权限处理。
use super::*;
use crate::backend::control::range::ConditionalBranch;

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
impl Compiler {
    /// false 表示常数地址已发射必然发生的原指令异常，没有后续访存。
    pub(in crate::backend) fn x64_memory_address(
        &mut self,
        instruction: &Instruction,
        address: Address,
        bytes: u8,
    ) -> Result<bool, CompileError> {
        self.x64_memory_address_wide(instruction, address, u16::from(bytes))
    }

    pub(in crate::backend) fn x64_memory_address_wide(
        &mut self,
        instruction: &Instruction,
        address: Address,
        bytes: u16,
    ) -> Result<bool, CompileError> {
        if let Some((value, relative)) = address.constant() {
            if relative {
                self.guest_constant(16, value);
            } else {
                self.rebase_safe = false;
                self.constant(16, value);
            }
            let width = self.x64_address_width.expect("validated x64 target");
            if !width.is_canonical(value)
                || !width.is_canonical(value.wrapping_add(u64::from(bytes - 1)))
            {
                self.exit(
                    ExitKind::X64GeneralProtection,
                    Value::Immediate(instruction.pc),
                    instruction.length,
                )?;
                return Ok(false);
            }
        } else {
            let base = self.read(address.base, 16)?;
            self.address(address, base)?;
            let fault = if address.segment.is_none()
                && matches!(address.base, Value::Register(Register::Gpr(4 | 5)))
            {
                ExitKind::X64StackFault
            } else {
                ExitKind::X64GeneralProtection
            };
            self.x64_memory_range_wide(instruction, fault, bytes);
        }
        dynasm!(self.code; .arch aarch64; add x16, x27, x16);
        Ok(true)
    }

    pub(in crate::backend) fn x64_alignment(&mut self, instruction: &Instruction, bytes: u8) {
        let fault = self.x64_fault_label(instruction, ExitKind::X64GeneralProtection);
        // 窗口基址按32字节对齐，平移保留不超过32字节的自然对齐条件。
        self.code
            .push_u32(0x9240_0000 | ((bytes.trailing_zeros() - 1) << 10) | (16 << 5) | 17);
        self.zero_condition(17, true, true, fault);
    }

    pub(super) fn x64_stack_address(
        &mut self,
        instruction: &Instruction,
        base: u8,
        push: bool,
        bytes: u8,
    ) {
        if push {
            dynasm!(self.code; .arch aarch64; sub x16, XSP(base), u32::from(bytes));
        } else {
            dynasm!(self.code; .arch aarch64; mov x16, X(base));
        }
        self.x64_memory_range(instruction, ExitKind::X64StackFault, bytes);
        dynasm!(self.code; .arch aarch64; add x16, x27, x16);
    }

    pub(super) fn x64_stack_read(&mut self, instruction: &Instruction, bytes: u8) {
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        // x23 是 x64 栈操作的捕获值，不对应 guest GPR，也不占延迟标志记录。
        self.code
            .push_u32(if bytes == 2 { 0x7940_0217 } else { 0xf940_0217 });
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
    }

    pub(super) fn x64_stack_store(&mut self, instruction: &Instruction, bytes: u8, source: u8) {
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        self.code
            .push_u32((if bytes == 2 { 0x7900_0200 } else { 0xf900_0200 }) | u32::from(source));
    }

    pub(super) fn x64_stack_write_probe(&mut self, instruction: &Instruction, bytes: u8) {
        self.x64_write_probe(instruction, bytes, false);
    }

    pub(in crate::backend) fn x64_write_probe(
        &mut self,
        instruction: &Instruction,
        bytes: u8,
        preserve_deferred: bool,
    ) {
        let preserved = self.layout(Layout {
            preserve_deferred,
            ..Layout::default()
        });
        let last = u32::from(bytes - 1);
        let ready = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64;
            add x17, x16, last; eor x17, x17, x16);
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
            dynasm!(self.code; .arch aarch64; add x16, x16, last);
            self.x64_cas_probe_byte(instruction, preserved);
            dynasm!(self.code; .arch aarch64; sub x16, x16, last);
            self.x64_cas_probe_byte(instruction, preserved);
        } else {
            self.x64_exclusive_write_probe(instruction, last, preserved, preserve_deferred);
        }
        self.code.dynamic_label(ready);
    }

    fn x64_cas_probe_byte(&mut self, instruction: &Instruction, layout: u32) {
        self.checkpoint(Pc::Guest(instruction.pc), layout, true);
        // CASB WZR,WZR,[X16]；匹配时0写回0，不匹配时也必须通过写权限检查。
        self.code.push_u32(0x08bf_7e1f);
        self.checkpoint(Pc::Guest(instruction.pc), layout, false);
    }

    fn x64_exclusive_write_probe(
        &mut self,
        instruction: &Instruction,
        last: u32,
        preserved: u32,
        preserve_deferred: bool,
    ) {
        self.store64(0, Frame::register_offset(0));
        let layout = self.layout(Layout {
            bindings: vec![Binding {
                register: Register::Gpr(0),
                location: Location::Frame(Register::Gpr(0)),
            }],
            preserve_deferred,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), layout, false);
        dynasm!(self.code; .arch aarch64; add x16, x16, last);
        self.x64_probe_byte(instruction, layout);
        dynasm!(self.code; .arch aarch64; sub x16, x16, last);
        self.x64_probe_byte(instruction, layout);
        self.load64(0, Frame::register_offset(0));
        self.checkpoint(Pc::Guest(instruction.pc), preserved, false);
    }

    pub(in crate::backend::control::x64) fn x64_probe_byte(
        &mut self,
        instruction: &Instruction,
        layout: u32,
    ) {
        let retry = self.code.new_dynamic_label();
        self.code.dynamic_label(retry);
        self.checkpoint(Pc::Guest(instruction.pc), layout, true);
        // 成功写回的值始终等于独占读取值；并发修改使STXR失败，不能覆盖别人的新值。
        dynasm!(self.code; .arch aarch64; ldxrb w0, [x16]; stxrb w17, w0, [x16]);
        self.checkpoint(Pc::Guest(instruction.pc), layout, false);
        self.zero_condition(17, false, true, retry);
    }
    /// x16 的高位必须是已声明 guest 线性地址位宽的符号扩展；不修改 NZCV。
    /// 单地址检查（控制目标）：符号扩展成立即 canonical，内核半区也属于 canonical。
    #[expect(
        clippy::identity_op,
        reason = "dynasm SBFX with a dynamic width expands the fixed zero lsb"
    )]
    pub(super) fn x64_canonical(&mut self, instruction: &Instruction, kind: ExitKind) {
        let bits = u32::from(self.x64_address_width.expect("validated x64 target").bits());
        let fault = self.x64_fault_label(instruction, kind);
        dynasm!(self.code; .arch aarch64;
            sbfx x17, x16, 0, bits; eor x17, x17, x16);
        self.zero_condition(17, true, true, fault);
    }

    pub(super) fn x64_memory_range(
        &mut self,
        instruction: &Instruction,
        kind: ExitKind,
        bytes: u8,
    ) {
        self.x64_memory_range_wide(instruction, kind, u16::from(bytes));
    }

    pub(in crate::backend) fn x64_memory_range_wide(
        &mut self,
        instruction: &Instruction,
        kind: ExitKind,
        bytes: u16,
    ) {
        let last = u32::from(bytes - 1);
        let shift = u32::from(self.x64_address_width.expect("validated x64 target").bits() - 1);
        let fault = self.x64_fault_label(instruction, kind);
        // guest 窗口只覆盖用户半区 [0, 2^(bits-1))。基址与末字节都必须落在其中，
        // 按位或的高位为 0 当且仅当两者都满足；负值与跨边界回绕由同一次判定拒绝。
        if last == 0 {
            dynasm!(self.code; .arch aarch64; lsr x17, x16, shift);
        } else {
            dynasm!(self.code; .arch aarch64;
                add x17, x16, last; orr x17, x17, x16; lsr x17, x17, shift);
        }
        self.zero_condition(17, true, true, fault);
    }
}
