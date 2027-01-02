//! x64 多副作用栈操作共用的地址、范围与跨页写权限处理。
use super::*;
use crate::backend::control::range::ConditionalBranch;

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
        if self.x64_constant_fault(instruction, address, bytes)? {
            return Ok(false);
        }
        if let Some((value, relative)) = address.constant() {
            if relative {
                self.guest_constant(16, value);
            } else {
                self.rebase_safe = false;
                self.constant(16, value);
            }
            dynasm!(self.code; .arch aarch64; add x16, x27, x16);
        } else if let Some(shadow) = self.shadow_of(&address) {
            self.shadow_address(address, shadow)?;
        } else {
            let base = self.read(address.base, 16)?;
            self.host_address(address, base)?;
        }
        Ok(true)
    }

    /// 编译期已知的非 canonical 常数地址：发射原指令的 #GP 并返回 true，后面没有访存。
    /// 运行期地址不检查（对标 Box64），落在窗口外由保护带或宿主映射报告 SIGSEGV。
    pub(in crate::backend) fn x64_constant_fault(
        &mut self,
        instruction: &Instruction,
        address: Address,
        bytes: u16,
    ) -> Result<bool, CompileError> {
        if self.isa != Isa::X64 {
            return Ok(false);
        }
        let width = self.x64_address_width.expect("validated x64 target");
        let Some((value, _)) = address.constant() else {
            return Ok(false);
        };
        if width.is_canonical(value) && width.is_canonical(value.wrapping_add(u64::from(bytes - 1)))
        {
            return Ok(false);
        }
        self.exit(
            ExitKind::X64GeneralProtection,
            Value::Immediate(instruction.pc),
            instruction.length,
        )?;
        Ok(true)
    }

    pub(in crate::backend) fn x64_alignment(&mut self, instruction: &Instruction, bytes: u8) {
        let fault = self.x64_fault_label(instruction, ExitKind::X64GeneralProtection);
        // 窗口基址按32字节对齐，平移保留不超过32字节的自然对齐条件。
        self.code
            .push_u32(0x9240_0000 | ((bytes.trailing_zeros() - 1) << 10) | (16 << 5) | 17);
        self.zero_condition(17, true, true, fault);
    }

    /// x16 = 映射后的栈顶。
    pub(super) fn x64_stack_top(&mut self) {
        if self.isa == Isa::X86 {
            // ADD X16, X27, W4, UXTW
            self.code.push_u32(0x8b24_4370);
        } else {
            dynasm!(self.code; .arch aarch64; add x16, x27, x4);
        }
    }

    pub(super) fn x64_stack_read(&mut self, instruction: &Instruction, bytes: u8) {
        let width = match bytes {
            2 => Width::Half,
            4 => Width::Word,
            _ => Width::Double,
        };
        if self.is_soft_mmu(instruction.pc) {
            self.x64_soft_mmu_load_ea(instruction, width, 23, 0, Pc::Guest(instruction.pc), 0);
            return;
        }
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        // x23 是栈操作的捕获值，不对应 guest GPR，也不占延迟标志记录。
        self.emit_x64_load(instruction.pc, width, 23, 16);
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
    }

    pub(super) fn x64_stack_store(&mut self, instruction: &Instruction, bytes: u8, source: u8) {
        let width = match bytes {
            2 => Width::Half,
            4 => Width::Word,
            _ => Width::Double,
        };
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        self.emit_x64_store(instruction.pc, width, source, 16);
    }

    pub(super) fn x64_add_sp(&mut self, bytes: u32) {
        if self.isa == Isa::X86 {
            dynasm!(self.code; .arch aarch64; add w4, w4, bytes);
        } else {
            dynasm!(self.code; .arch aarch64; add x4, x4, bytes);
        }
    }

    pub(super) fn x64_sub_sp(&mut self, bytes: u32) {
        if self.isa == Isa::X86 {
            dynasm!(self.code; .arch aarch64; sub w4, w4, bytes);
        } else {
            dynasm!(self.code; .arch aarch64; sub x4, x4, bytes);
        }
    }

    /// 普通压栈：先递减 RSP/ESP，再按 `[X27, X4]` 存入 data。store 故障或未执行时 RSP/ESP
    /// 由递减后的值加回；store 本身是提交点。与普通 MOV 相同，跨页 store 在后一页
    /// 故障前可能已写入前一页，重做写入相同字节，故障交付给 guest 时可见。
    pub(super) fn x64_stack_push(&mut self, instruction: &Instruction, bytes: u8, data: u8) {
        if self.is_soft_mmu(instruction.pc) {
            debug_assert!(!matches!(data, 16 | 17));
            let x86 = self.isa == Isa::X86;
            if x86 {
                dynasm!(self.code; .arch aarch64; sub w16, w4, u32::from(bytes));
            } else {
                dynasm!(self.code; .arch aarch64; sub x16, x4, u32::from(bytes));
            }
            let fault_point = self.make_point(Pc::Guest(instruction.pc), 0, true);
            let done_point =
                self.make_point(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
            let cross = self.code.new_dynamic_label();
            let done = self.code.new_dynamic_label();
            let target0 = if data == 31 {
                crate::soft_mmu::TargetSlot::Zero
            } else {
                crate::soft_mmu::TargetSlot::HwGpr(data)
            };
            let desc = crate::soft_mmu::SoftMmuCrossDesc::encode_normal(
                crate::soft_mmu::SoftMmuNormalDesc {
                    op: crate::soft_mmu::SoftMmuOp::GprStore,
                    size_log2: bytes.trailing_zeros() as u8,
                    ext: crate::soft_mmu::SoftMmuExt::Zero64,
                    wb_is_pre: true,
                    wb_wrap32: x86,
                    target0,
                    target1: crate::soft_mmu::TargetSlot::None,
                    wb_target: crate::soft_mmu::TargetSlot::HwGpr(4),
                    wb_delta: 0,
                },
            );
            self.queue_soft_mmu_cross(crate::backend::memory::SoftMmuCrossStub {
                label: cross,
                fault_point,
                resume_point: done_point,
                resume_label: done,
                desc,
                slow_brk: crate::soft_mmu::SOFT_MMU_BRK_SLOW_WRITE,
                prepare: crate::backend::memory::CrossPrepare::None,
                reload_x16: false,
            });
            self.emit_soft_mmu_translate(
                bytes,
                crate::backend::memory::SoftMmuAccess::Write,
                Some(cross),
                fault_point,
                false,
            );
            self.x64_sub_sp(u32::from(bytes));
            let layout = self.layout(Layout {
                bindings: vec![Binding {
                    register: Register::Gpr(4),
                    location: Location::Displaced {
                        hardware: 4,
                        delta: i64::from(bytes),
                    },
                }],
                ..Layout::default()
            });
            self.checkpoint(Pc::Guest(instruction.pc), layout, true);
            let width = match bytes {
                2 => Width::Half,
                4 => Width::Word,
                _ => Width::Double,
            };
            self.emit_x64_store(instruction.pc, width, data, 16);
            self.code.dynamic_label(done);
            self.restore_point(done_point);
            return;
        }
        let width = match bytes {
            2 => Width::Half,
            4 => Width::Word,
            _ => Width::Double,
        };
        self.x64_stack_push_direct(instruction, width, data);
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
    }

    /// Direct 模式共用压栈发射：递减 RSP/ESP、配置回滚布局并按当前 TSO 档位写入栈顶。
    pub(super) fn x64_stack_push_direct(
        &mut self,
        instruction: &Instruction,
        width: Width,
        data: u8,
    ) {
        debug_assert_ne!(data, 16);
        let bytes = u32::from(width.bits() / 8);
        let order = self.x64_store_order(instruction.pc);
        self.x64_sub_sp(bytes);
        let layout = self.layout(Layout {
            bindings: vec![Binding {
                register: Register::Gpr(4),
                location: Location::Displaced {
                    hardware: 4,
                    delta: i64::from(bytes),
                },
            }],
            ..Layout::default()
        });
        if matches!(order, X64StoreOrder::Lrcpc2 | X64StoreOrder::Stlr) {
            self.checkpoint(Pc::Guest(instruction.pc), layout, false);
            self.x64_stack_top();
            self.checkpoint(Pc::Guest(instruction.pc), layout, true);
            self.emit_x64_store(instruction.pc, width, data, 16);
        } else {
            if order == X64StoreOrder::HalfBarrier {
                self.checkpoint(Pc::Guest(instruction.pc), layout, false);
                self.code.push_u32(DMB_ISH);
            }
            self.checkpoint(Pc::Guest(instruction.pc), layout, true);
            // STRH/STR W/STR X (register) data, [X27, X4]
            let op = match width {
                Width::Half => 0x7820_6800,
                Width::Word => 0xb820_6800,
                _ => 0xf820_6800,
            };
            self.code
                .push_u32(op | (4 << 16) | (27 << 5) | u32::from(data));
        }
    }

    pub(in crate::backend) fn x64_write_probe(
        &mut self,
        instruction: &Instruction,
        bytes: u8,
        preserve_deferred: bool,
    ) {
        if bytes <= 1 || self.is_soft_mmu(instruction.pc) {
            return;
        }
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
    /// register 的高位必须是已声明 guest 线性地址位宽的符号扩展，否则转 fault；
    /// 只用 x17，不修改 NZCV。单地址检查（控制目标）：内核半区也属于 canonical。
    pub(in crate::backend) fn x64_canonical_register(&mut self, register: u8, fault: DynamicLabel) {
        let bits = u32::from(self.x64_address_width.expect("validated x64 target").bits());
        dynasm!(self.code; .arch aarch64;
            sbfx x17, X(register), 0, bits; eor x17, x17, X(register));
        self.zero_condition(17, true, true, fault);
    }
}
