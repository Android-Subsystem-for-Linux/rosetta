//! 指令之间 x64 延迟记录的写回与已知标志能否延续。
use super::*;

impl Compiler {
    /// 这些指令的未提交恢复点从 Frame.deferred 取指令开始时的记录
    /// （preserve_deferred 或原子完成记录），因此记录变化后先写回。
    pub(super) fn x64_publish_deferred(&mut self, operation: &Operation) {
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
    pub(super) fn x64_keeps_nzcv(operation: &Operation) -> bool {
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
                | Operation::Move { .. }
                | Operation::Extend { .. }
                | Operation::Address { .. }
                | Operation::Load { .. }
                | Operation::Store { .. }
                | Operation::SimdMemory { .. }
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

    pub(super) fn x64_keeps_deferred(operation: &Operation) -> bool {
        !matches!(
            operation,
            Operation::Vector(VectorOp::Compare { .. } | VectorOp::Test { .. })
        ) && matches!(
            operation,
            Operation::Vector(_)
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
        )
    }
}
