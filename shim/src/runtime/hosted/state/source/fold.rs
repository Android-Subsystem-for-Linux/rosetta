//! 只有一条入口指令的 x64 产物在编译期折叠它读取的 guest 数据：PLT 一类
//! `JMP/CALL [m64]` 的常数内存目标，以及单字节 INT3 在公开直接调用缓存中的条目。
//! 读取是产物执行的第一个访存，之后没有回到它的路径；数据页去写后，其他线程的写入
//! 在写故障时先撤下产物再完成，与它们在这次读取之后才写入的次序一致。
use super::*;
use crate::{
    ir::{ExitKind, Operand, Operation},
    source::{Bridge, Reads},
};
use shim_abi::{EXECUTION_BRIDGE_PROBES, EXECUTION_BRIDGE_SLOTS, ExecutionBridge};
use zerocopy::FromBytes;

impl State {
    /// 只有一条入口指令的 x64 产物才可能折叠。
    pub(super) fn may_fold(block: &Block) -> bool {
        matches!(block.instructions(), [instruction]
            if block.source().isa() == Isa::X64 && instruction.pc == block.entry())
    }

    /// 调用方持 AS 与 Code 锁；不能折叠时原样返回。
    pub(super) fn fold(
        space: &mut AddressSpace,
        bridge_cache: u64,
        block: Block,
    ) -> io::Result<Block> {
        let [instruction] = block.instructions() else {
            return Ok(block);
        };
        if !Self::may_fold(&block) {
            return Ok(block);
        }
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
            if slot.pc == pc {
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
