//! 原生标量 RMW 保留一次原子提交，普通数据寄存器直接驻留。
use super::{Access, CompileError, Compiler};
use crate::{
    ir::*,
    recovery::{Binding, Layout, Location, Pc},
    source::Isa,
};
use dynasm::dynasm;
use dynasmrt::DynasmApi;

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
impl Compiler {
    #[expect(
        clippy::too_many_arguments,
        reason = "RMW keeps its operation, architectural operands, width and independent A/R bits explicit"
    )]
    pub(in crate::backend) fn atomic_rmw(
        &mut self,
        instruction: &Instruction,
        kind: Rmw,
        source: Register,
        destination: Register,
        base: Register,
        width: Width,
        acquire: bool,
        release: bool,
    ) -> Result<(), CompileError> {
        if self.isa != Isa::A64 {
            return Err(CompileError::Unsupported("non-A64 scalar RMW"));
        }
        let result = match destination {
            Register::Gpr(index) if index < 31 && !Self::reserved(index) => index,
            Register::Gpr(index) if index < 31 => 17,
            Register::Zero => 31,
            _ => return Err(CompileError::Register),
        };
        let hardware = self.memory_base(Value::Register(base), instruction, Access::Read)?;
        dynasm!(self.code; .arch aarch64; add x16, x27, X(hardware));
        let data = self.read(Value::Register(source), 17)?;
        // Window projection replaces native Rn. If guest Rt is also Rn, a Data
        // Abort must recover that input from the unchanged projected address.
        let before = if destination == base && result != 17 && result != 31 {
            self.layout(Layout {
                bindings: vec![Binding {
                    register: destination,
                    location: Location::GuestAddress(16),
                }],
                ..Layout::default()
            })
        } else {
            0
        };
        self.checkpoint(Pc::Guest(instruction.pc), before, true);
        let size = width.bits().trailing_zeros() - 3;
        self.code.push_u32(
            0x3820_0000
                | (size << 30)
                | (u32::from(acquire) << 23)
                | (u32::from(release) << 22)
                | (u32::from(data) << 16)
                | ((kind as u32) << 12)
                | (16 << 5)
                | u32::from(result),
        );
        let bindings = if result == 17 {
            vec![Binding {
                register: destination,
                location: Location::Hardware(result),
            }]
        } else {
            Vec::new()
        };
        self.memory_checkpoint(instruction, &bindings);
        if result == 17 {
            self.write(destination, result, width)?;
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        }
        Ok(())
    }
}
