//! 原生标量 RMW 保留一次原子提交，普通数据寄存器直接驻留。
use super::{Access, CompileError, Compiler};
use crate::{
    ir::*,
    recovery::{Binding, Layout, Location, Pc},
    source::Isa,
};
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
        let rn = self.register_base(Value::Register(base), instruction, Access::Read)?;
        let data = self.read(Value::Register(source), 17)?;
        // Window projection replaces native Rn. If guest Rt is also Rn, a Data
        // Abort must recover that input from the unchanged projected address.
        let before = if destination == base && result != 17 && result != 31 {
            self.layout(Layout {
                bindings: [Binding {
                    register: destination,
                    location: Location::GuestAddress(16),
                }]
                .into(),
                ..Layout::default()
            })
        } else {
            0
        };
        self.checkpoint(Pc::Guest(instruction.pc), before, true);
        self.emit_ldop(kind, width, acquire, release, data, rn as u8, result);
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
