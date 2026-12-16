//! 入口形态确定的短产物在编译期折叠其读取的 guest 数据：
//! - x64 单指令产物：PLT 一类 `JMP/CALL [m64]` 的常数内存目标，以及单字节 INT3 在直接调用缓存中的条目；
//! - A64 四指令 PLT 产物：`ADRP x16; LDR x17, [x16, #o]; ADD x16, x16, #o; BR x17` 的 GOT 项。
//!
//! 数据页可写时去写保护并经写故障自动撤下；只读页（如 Full-RELRO `.got.plt`）登记入
//! `folded_readonly` 由映射编辑暂停并撤下。
use super::*;
use crate::{
    backend::Compiler,
    ir::{ExitKind, Operand, Operation},
    source::{Bridge, Reads},
};
use shim_abi::{EXECUTION_BRIDGE_PROBES, EXECUTION_BRIDGE_SLOTS, ExecutionBridge};
use zerocopy::FromBytes;

impl State {
    /// x64 单指令产物或 A64 四指令 PLT 产物才可能折叠。
    pub(super) fn may_fold(block: &Block) -> bool {
        let instructions = block.instructions();
        match block.source().isa() {
            Isa::X64 => matches!(instructions, [instruction] if instruction.pc == block.entry()),
            Isa::A64 => {
                instructions.len() == 4
                    && instructions[0].pc == block.entry()
                    && Compiler::a64_plt(instructions, 0).is_some()
            }
        }
    }

    /// 调用方持 AS 与 Code 锁；不能折叠时原样返回。
    pub(super) fn fold(
        space: &mut AddressSpace,
        bridge_cache: u64,
        block: Block,
    ) -> io::Result<Block> {
        if !Self::may_fold(&block) {
            return Ok(block);
        }
        if block.source().isa() == Isa::A64 {
            let Some(plt) = Compiler::a64_plt(block.instructions(), 0) else {
                return Ok(block);
            };
            let address = plt.address();
            let reads = Self::fold_bytes(space, address, 8)?
                .and_then(|bytes| Reads::new(vec![(address, bytes)], None).ok());
            return Ok(match reads {
                Some(reads) => block.with_reads(reads),
                None => block,
            });
        }
        let instruction = &block.instructions()[0];
        let reads = match instruction.operation {
            Operation::X64Jump {
                target: Operand::Memory(address),
            }
            | Operation::X64Call {
                target: Operand::Memory(address),
            } => match address.constant() {
                Some((address, _)) => Self::fold_bytes(space, address, 8)?
                    .and_then(|bytes| Reads::new(vec![(address, bytes)], None).ok()),
                None => None,
            },
            Operation::Exit {
                kind: ExitKind::X64Breakpoint,
                ..
            } if instruction.length == 1 && bridge_cache != 0 => {
                Self::fold_bridge(space, bridge_cache, instruction.pc)?
            }
            _ => None,
        };
        Ok(match reads {
            Some(reads) => block.with_reads(reads),
            None => block,
        })
    }

    /// 去写后读到的 length 字节；不能折叠时为 None。
    fn fold_bytes(
        space: &mut AddressSpace,
        address: u64,
        length: usize,
    ) -> io::Result<Option<Arc<[u8]>>> {
        let Some(end) = address.checked_add(length as u64) else {
            return Ok(None);
        };
        if !space.watch_data(address..end)? {
            return Ok(None);
        }
        Ok(space
            .read_source_bytes(address, length)
            .ok()
            .filter(|bytes| bytes.len() == length)
            .map(Into::into))
    }

    /// 与 bridge 汇编相同，从 `(pc >> 2)` 的槽起探测到 pc 的条目、空槽或探测上限。
    /// 探测过的槽全部计入读取：没有条目时产物仍查缓存，登记写入使它重新编译。
    fn fold_bridge(space: &mut AddressSpace, cache: u64, pc: u64) -> io::Result<Option<Reads>> {
        let size = size_of::<ExecutionBridge>();
        let mut reads = Vec::with_capacity(EXECUTION_BRIDGE_PROBES);
        let mut bridge = None;
        for probe in 0..EXECUTION_BRIDGE_PROBES as u64 {
            let index = ((pc >> 2) + probe) & (EXECUTION_BRIDGE_SLOTS as u64 - 1);
            let address = cache + index * size as u64;
            let Some(bytes) = Self::fold_bytes(space, address, size)? else {
                return Ok(None);
            };
            let slot = ExecutionBridge::read_from_bytes(&bytes).expect("bridge slot bytes");
            reads.push((address, bytes));
            if slot.pc == pc && (slot.seq & 1) == 0 {
                bridge = Some(Bridge {
                    pc,
                    target: slot.target,
                    continuation: slot.continuation,
                });
                break;
            }
            if slot.pc == 0 {
                break;
            }
        }
        Ok(Reads::new(reads, bridge).ok())
    }
}
