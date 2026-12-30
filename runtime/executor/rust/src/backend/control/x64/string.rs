//! x64 MOVS/STOS/LODS：普通与 REP、DF、地址宽度和逐迭代精确提交。
use super::*;

#[derive(Clone, Copy)]
struct Iteration {
    kind: StringKind,
    repeat: bool,
    address_width: AddressWidth,
    source_segment: Option<Tls>,
    width: Width,
}

impl Compiler {
    pub(in crate::backend) fn x64_string(
        &mut self,
        instruction: &Instruction,
        kind: StringKind,
        repeat: bool,
        address_width: AddressWidth,
        source_segment: Option<Tls>,
        width: Width,
    ) -> Result<(), CompileError> {
        let preserve = self.preserve_deferred_layout();
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        let done = self.code.new_dynamic_label();
        let body = self.code.new_dynamic_label();
        if repeat {
            self.x64_string_count_branch(1, address_width, false, done);
        }
        self.x64_string_step(width);
        if kind == StringKind::Store {
            let source = self.read(Value::Register(Register::Gpr(0)), 23)?;
            if source != 23 {
                dynasm!(self.code; .arch aarch64; mov x23, X(source));
            }
        }
        // 字符串不改变 RFLAGS，但地址和循环辅助代码不保留原生 NZCV。
        self.known_flags = None;
        if repeat
            && kind == StringKind::Store
            && width == Width::Byte
            && address_width == AddressWidth::Bits64
        {
            self.x64_string_wide_store(instruction, preserve, body, done);
        }
        self.code.dynamic_label(body);
        let iteration = Iteration {
            kind,
            repeat,
            address_width,
            source_segment,
            width,
        };
        self.x64_string_body(instruction, iteration, preserve)?;
        if repeat {
            self.x64_string_count_branch(1, address_width, true, body);
        }
        self.code.dynamic_label(done);
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
        Ok(())
    }

    pub(super) fn x64_string_count_branch(
        &mut self,
        register: u8,
        address_width: AddressWidth,
        nonzero: bool,
        target: DynamicLabel,
    ) {
        match address_width {
            AddressWidth::Bits64 => self.zero_condition(register, true, nonzero, target),
            AddressWidth::Bits32 => self.zero_condition(register, false, nonzero, target),
            AddressWidth::Bits16 => {
                dynasm!(self.code; .arch aarch64; and w16, W(register), 0xffff);
                self.zero_condition(16, false, nonzero, target);
            }
        }
    }

    /// `REP STOSB`（`DF=0` 且 64 位地址）：在单个 4 KiB 页内按 16 字节批量写入，
    /// 跨页处退回单字节推进，保持与逐字节路径一致的故障地址、RCX/RDI 与内存前缀。
    fn x64_string_wide_store(
        &mut self,
        instruction: &Instruction,
        preserve: u32,
        byte_body: DynamicLabel,
        done: DynamicLabel,
    ) {
        let wide_body = self.code.new_dynamic_label();
        let wide_edge = self.code.new_dynamic_label();
        let layout = self.x64_string_commit_layout(StringKind::Store, true);
        // DF=1 时 x25 为 -1（符号位为 1），直接走单字节循环。
        self.x64_bit_condition(25, 63, true, byte_body);
        dynasm!(self.code; .arch aarch64; cmp x1, 16; b.lo =>byte_body);
        // DUP V16.16B, W23：把 AL 广播到 16 字节。
        self.code.push_u32(0x4e01_0ef0);
        // Fast-string 入口屏障：StoreRelease/ScalarTso 档不逐 16B 排序，入口一次 DMB ISH 保前序存储不重排越界。
        if self.x64_tso.orders_scalar_stores() && !self.x64_tso.orders_simd() {
            self.code.push_u32(DMB_ISH);
        }
        self.code.dynamic_label(wide_body);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        let soft_mmu = self.is_soft_mmu(instruction.pc);
        if soft_mmu {
            dynasm!(self.code; .arch aarch64;
                mov x16, x7;
                add x17, x16, 15;
                eor x17, x17, x16
            );
            self.x64_bit_condition(17, 12, true, wide_edge);
            let wide_fault = self.make_point(Pc::Guest(instruction.pc), preserve, true);
            self.emit_soft_mmu_translate(
                16,
                crate::backend::memory::SoftMmuAccess::Write,
                None,
                wide_fault,
                false,
            );
        } else {
            dynasm!(self.code; .arch aarch64;
                add x16, x27, x7;
                add x17, x16, 15;
                eor x17, x17, x16
            );
            self.x64_bit_condition(17, 12, true, wide_edge);
        }
        self.x64_string_save_old(StringKind::Store, true);
        self.checkpoint(Pc::Guest(instruction.pc), layout, false);
        dynasm!(self.code; .arch aarch64; add x7, x7, 16; sub x1, x1, 16);
        self.checkpoint(Pc::Guest(instruction.pc), layout, true);
        self.emit_x64_simd_store(instruction.pc, SimdWidth::Quad, 16, 16);
        self.x64_string_iterated(instruction, true);
        self.zero_condition(1, true, false, done);
        dynasm!(self.code; .arch aarch64; cmp x1, 16; b.hs =>wide_body; b =>byte_body; =>wide_edge);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        if soft_mmu {
            // x16 仍持有未推进的 x7（guest_ea）；单字节写转换在保存 x17 前完成。
            let edge_fault = self.make_point(Pc::Guest(instruction.pc), preserve, true);
            self.emit_soft_mmu_translate(
                1,
                crate::backend::memory::SoftMmuAccess::Write,
                None,
                edge_fault,
                false,
            );
        }
        self.x64_string_save_old(StringKind::Store, true);
        self.checkpoint(Pc::Guest(instruction.pc), layout, false);
        dynasm!(self.code; .arch aarch64; add x7, x7, 1; sub x1, x1, 1);
        self.checkpoint(Pc::Guest(instruction.pc), layout, true);
        self.emit_x64_store(instruction.pc, Width::Byte, 23, 16);
        self.x64_string_iterated(instruction, true);
        self.zero_condition(1, true, false, done);
        dynasm!(self.code; .arch aarch64; cmp x1, 16; b.hs =>wide_body);
    }

    pub(in crate::backend) fn x64_string_step(&mut self, width: Width) {
        let forward = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        self.load64(16, Frame::FLAGS);
        dynasm!(self.code; .arch aarch64; and x16, x16, 0x400);
        self.zero_condition(16, true, false, forward);
        self.constant(25, 0u64.wrapping_sub(u64::from(width.bits() / 8)));
        dynasm!(self.code; .arch aarch64; b =>done; =>forward);
        self.constant(25, u64::from(width.bits() / 8));
        self.code.dynamic_label(done);
    }

    fn x64_string_body(
        &mut self,
        instruction: &Instruction,
        iteration: Iteration,
        preserve: u32,
    ) -> Result<(), CompileError> {
        let Iteration {
            kind,
            repeat,
            address_width,
            source_segment,
            width,
        } = iteration;
        let source = Self::x64_string_address(6, address_width, source_segment);
        let destination = Self::x64_string_address(7, address_width, None);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        let soft_mmu = self.is_soft_mmu(instruction.pc);
        let iterated_pc = if repeat {
            instruction.pc
        } else {
            instruction.next_pc_for(self.isa)
        };
        match kind {
            StringKind::Move | StringKind::Store => {
                if kind == StringKind::Move
                    && !self.x64_string_read(instruction, source, width, preserve, 23)?
                {
                    return Ok(());
                }
                if soft_mmu {
                    if !self.x64_guest_address(
                        instruction,
                        destination,
                        u16::from(width.bits() / 8),
                    )? {
                        return Ok(());
                    }
                    // Soft-MMU 模式下影子关闭，使用 x30 保存旧 RCX 以避让 x16/x17。
                    self.x64_string_save_old_soft_mmu(kind, repeat);
                    let layout = self.x64_string_commit_layout_soft_mmu(kind, repeat);
                    self.checkpoint(Pc::Guest(instruction.pc), layout, false);
                    self.x64_string_advance(kind, repeat, address_width);
                    self.x64_soft_mmu_store_ea(
                        instruction,
                        width,
                        23,
                        layout,
                        Pc::Guest(iterated_pc),
                        0,
                    );
                    return Ok(());
                }
                if !self.x64_memory_address(instruction, destination, width.bits() / 8)? {
                    return Ok(());
                }
                self.x64_write_probe(instruction, width.bits() / 8, true);
                self.x64_string_save_old(kind, repeat);
                let layout = self.x64_string_commit_layout(kind, repeat);
                self.checkpoint(Pc::Guest(instruction.pc), layout, false);
                self.x64_string_advance(kind, repeat, address_width);
                self.checkpoint(Pc::Guest(instruction.pc), layout, true);
                self.emit_store(width, 23, 16);
                self.x64_string_iterated(instruction, repeat);
            }
            StringKind::Load => {
                if soft_mmu {
                    if !self.x64_guest_address(instruction, source, u16::from(width.bits() / 8))? {
                        return Ok(());
                    }
                    self.x64_string_save_old_soft_mmu(kind, repeat);
                    let layout = self.x64_string_commit_layout_soft_mmu(kind, repeat);
                    self.checkpoint(Pc::Guest(instruction.pc), layout, false);
                    self.x64_string_advance(kind, repeat, address_width);
                    self.x64_soft_mmu_load_ea(
                        instruction,
                        width,
                        23,
                        layout,
                        Pc::Guest(instruction.pc),
                        layout,
                    );
                    self.write(Register::Gpr(0), 23, width)?;
                    self.x64_string_iterated(instruction, repeat);
                    return Ok(());
                }
                if !self.x64_memory_address(instruction, source, width.bits() / 8)? {
                    return Ok(());
                }
                self.x64_string_save_old(kind, repeat);
                let layout = self.x64_string_commit_layout(kind, repeat);
                self.checkpoint(Pc::Guest(instruction.pc), layout, false);
                self.x64_string_advance(kind, repeat, address_width);
                self.checkpoint(Pc::Guest(instruction.pc), layout, true);
                self.emit_load(width, 23, 16);
                self.checkpoint(Pc::Guest(instruction.pc), layout, false);
                self.write(Register::Gpr(0), 23, width)?;
                self.x64_string_iterated(instruction, repeat);
            }
        }
        Ok(())
    }

    /// 一次迭代已提交。REP 的回边与剩余迭代仍属于本指令：在此打断时从
    /// REP 的 PC 以已推进的 RCX/RSI/RDI 继续，计数为零时重新执行即结束。
    fn x64_string_iterated(&mut self, instruction: &Instruction, repeat: bool) {
        let pc = if repeat {
            instruction.pc
        } else {
            instruction.next_pc_for(self.isa)
        };
        self.checkpoint(Pc::Guest(pc), 0, false);
    }

    pub(in crate::backend) fn x64_string_address(
        base: u8,
        address_width: AddressWidth,
        segment: Option<Tls>,
    ) -> Address {
        Address {
            base: Value::Register(Register::Gpr(base)),
            index: None,
            displacement: 0,
            address_width,
            segment,
        }
    }

    pub(in crate::backend) fn x64_string_read(
        &mut self,
        instruction: &Instruction,
        address: Address,
        width: Width,
        preserve: u32,
        destination: u8,
    ) -> Result<bool, CompileError> {
        if self.is_soft_mmu(instruction.pc) {
            if !self.x64_guest_address(instruction, address, u16::from(width.bits() / 8))? {
                return Ok(false);
            }
            self.x64_soft_mmu_load_ea(
                instruction,
                width,
                destination,
                preserve,
                Pc::Guest(instruction.pc),
                preserve,
            );
            return Ok(true);
        }
        if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
            return Ok(false);
        }
        self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
        self.emit_load(width, destination, 16);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        Ok(true)
    }

    fn x64_string_saved_pairs(kind: StringKind) -> &'static [(u8, u8)] {
        match kind {
            StringKind::Move => &[(6, 24), (7, 26)],
            StringKind::Store => &[(7, 26)],
            StringKind::Load => &[(6, 24), (0, 26)],
        }
    }

    pub(super) fn x64_string_advance_pointers(
        &mut self,
        pointers: &[u8],
        repeat: bool,
        address_width: AddressWidth,
    ) {
        for &pointer in pointers {
            match address_width {
                AddressWidth::Bits16 => {
                    dynasm!(self.code; .arch aarch64;
                        add w29, W(pointer), w25;
                        bfi X(pointer), x29, 0, 16
                    );
                }
                AddressWidth::Bits32 => {
                    dynasm!(self.code; .arch aarch64; add W(pointer), W(pointer), w25);
                }
                AddressWidth::Bits64 => {
                    dynasm!(self.code; .arch aarch64; add X(pointer), X(pointer), x25);
                }
            }
        }
        if repeat {
            match address_width {
                AddressWidth::Bits16 => {
                    dynasm!(self.code; .arch aarch64; sub w29, w1, 1; bfi x1, x29, 0, 16);
                }
                AddressWidth::Bits32 => dynasm!(self.code; .arch aarch64; sub w1, w1, 1),
                AddressWidth::Bits64 => dynasm!(self.code; .arch aarch64; sub x1, x1, 1),
            }
        }
    }

    pub(super) fn x64_string_save_registers(&mut self, pairs: &[(u8, u8)], repeat: bool) {
        for &(source, destination) in pairs {
            dynasm!(self.code; .arch aarch64; mov X(destination), X(source));
        }
        if repeat {
            dynasm!(self.code; .arch aarch64; mov x17, x1);
        }
    }

    pub(super) fn x64_string_commit_bindings(
        &mut self,
        pairs: &[(u8, u8)],
        repeat: bool,
        preserve_deferred: bool,
    ) -> u32 {
        let mut bindings = Vec::with_capacity(pairs.len() + usize::from(repeat));
        for &(register, location) in pairs {
            bindings.push(Binding {
                register: Register::Gpr(register),
                location: Location::Hardware(location),
            });
        }
        if repeat {
            bindings.push(Binding {
                register: Register::Gpr(1),
                location: Location::Hardware(17),
            });
        }
        self.layout(Layout {
            bindings,
            preserve_deferred,
            ..Layout::default()
        })
    }

    fn x64_string_advance(&mut self, kind: StringKind, repeat: bool, address_width: AddressWidth) {
        let pointers: &[u8] = match kind {
            StringKind::Move => &[6, 7],
            StringKind::Store => &[7],
            StringKind::Load => &[6],
        };
        self.x64_string_advance_pointers(pointers, repeat, address_width);
    }

    fn x64_string_save_old(&mut self, kind: StringKind, repeat: bool) {
        self.x64_string_save_registers(Self::x64_string_saved_pairs(kind), repeat);
    }

    fn x64_string_commit_layout(&mut self, kind: StringKind, repeat: bool) -> u32 {
        self.x64_string_commit_bindings(Self::x64_string_saved_pairs(kind), repeat, true)
    }

    fn x64_string_save_old_soft_mmu(&mut self, kind: StringKind, repeat: bool) {
        for &(source, destination) in Self::x64_string_saved_pairs(kind) {
            dynasm!(self.code; .arch aarch64; mov X(destination), X(source));
        }
        if repeat {
            dynasm!(self.code; .arch aarch64; mov x30, x1);
        }
    }

    fn x64_string_commit_layout_soft_mmu(&mut self, kind: StringKind, repeat: bool) -> u32 {
        let pairs = Self::x64_string_saved_pairs(kind);
        let mut bindings = Vec::with_capacity(pairs.len() + usize::from(repeat));
        for &(register, location) in pairs {
            bindings.push(Binding {
                register: Register::Gpr(register),
                location: Location::Hardware(location),
            });
        }
        if repeat {
            bindings.push(Binding {
                register: Register::Gpr(1),
                location: Location::Hardware(30),
            });
        }
        self.layout(Layout {
            bindings,
            preserve_deferred: true,
            ..Layout::default()
        })
    }
}
