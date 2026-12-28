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
use asl_abi_shim::{EXECUTION_BRIDGE_PROBES, EXECUTION_BRIDGE_SLOTS, ExecutionBridge};
use std::ops::Range;
use zerocopy::FromBytes;

pub(super) enum FoldOutcome {
    Done(Block),
    WatchSuspend(Vec<Range<u64>>),
}

enum FoldRead<T> {
    Ready(Option<T>),
    WatchSuspend(Range<u64>),
}

impl State {
    /// x64/x86 单指令产物、CET `.plt.sec`（`ENDBR* + JMP/CALL [m]`）或 A64 四指令 PLT 产物才可能折叠。
    pub(super) fn may_fold(block: &Block) -> bool {
        let instructions = block.instructions();
        let isa = block.source().isa();
        match isa {
            Isa::X64 | Isa::X86 => match instructions {
                [instruction] => instruction.pc == block.entry(),
                [nop, jump] => {
                    nop.pc == block.entry()
                        && matches!(nop.operation, Operation::Nop)
                        && nop.next_pc_for(isa) == jump.pc
                        && matches!(
                            jump.operation,
                            Operation::X64Jump {
                                target: Operand::Memory(_),
                            } | Operation::X64Call {
                                target: Operand::Memory(_),
                            }
                        )
                }
                _ => false,
            },
            Isa::A64 => {
                instructions.len() == 4
                    && instructions[0].pc == block.entry()
                    && Compiler::a64_plt(instructions, 0).is_some()
            }
        }
    }

    #[cfg(test)]
    pub(super) fn fold(
        space: &mut AddressSpace,
        bridge_cache: u64,
        block: Block,
    ) -> io::Result<Block> {
        for _ in 0..EXECUTION_BRIDGE_PROBES + 4 {
            match Self::fold_reads(space, bridge_cache, &block)? {
                FoldRead::Ready(Some(reads)) => return Ok(block.with_reads(reads)),
                FoldRead::Ready(None) => return Ok(block),
                FoldRead::WatchSuspend(range) => space.watch_code(range)?,
            }
        }
        Err(io::Error::other(
            "fold exceeded watch suspend retry limit in test",
        ))
    }

    /// 调用方持 AS 与 Code 锁；不能折叠时原样返回，16 KiB 宿主需要暂停施加写监视时返回 `WatchSuspend`。
    pub(super) fn fold_checked(
        space: &mut AddressSpace,
        bridge_cache: u64,
        block: Block,
    ) -> io::Result<FoldOutcome> {
        Ok(match Self::fold_reads(space, bridge_cache, &block)? {
            FoldRead::WatchSuspend(range) => FoldOutcome::WatchSuspend(vec![range]),
            FoldRead::Ready(Some(reads)) => FoldOutcome::Done(block.with_reads(reads)),
            FoldRead::Ready(None) => FoldOutcome::Done(block),
        })
    }

    fn fold_reads(
        space: &mut AddressSpace,
        bridge_cache: u64,
        block: &Block,
    ) -> io::Result<FoldRead<Reads>> {
        if !Self::may_fold(block) {
            return Ok(FoldRead::Ready(None));
        }
        if block.source().isa() == Isa::A64 {
            let Some(plt) = Compiler::a64_plt(block.instructions(), 0) else {
                return Ok(FoldRead::Ready(None));
            };
            let address = plt.address();
            return match Self::fold_bytes(space, address, 8)? {
                FoldRead::WatchSuspend(range) => Ok(FoldRead::WatchSuspend(range)),
                FoldRead::Ready(bytes) => {
                    Ok(FoldRead::Ready(bytes.and_then(|bytes| {
                        Reads::new(vec![(address, bytes)], None).ok()
                    })))
                }
            };
        }
        let isa = block.source().isa();
        let instruction = match block.instructions() {
            [instruction] => instruction,
            [_, jump] => jump,
            _ => return Ok(FoldRead::Ready(None)),
        };
        match (isa, &instruction.operation) {
            (
                Isa::X64,
                Operation::X64Jump {
                    target: Operand::Memory(address),
                },
            ) => match address.constant() {
                Some((got_addr, _)) => Self::fold_x64_jump(space, bridge_cache, got_addr),
                None => Ok(FoldRead::Ready(None)),
            },
            (
                Isa::X86,
                Operation::X64Jump {
                    target: Operand::Memory(address),
                }
                | Operation::X64Call {
                    target: Operand::Memory(address),
                },
            ) => match address.constant() {
                Some((address, _)) => match Self::fold_bytes(space, address, 4)? {
                    FoldRead::WatchSuspend(range) => Ok(FoldRead::WatchSuspend(range)),
                    FoldRead::Ready(bytes) => {
                        Ok(FoldRead::Ready(bytes.and_then(|bytes| {
                            Reads::new(vec![(address, bytes)], None).ok()
                        })))
                    }
                },
                None => Ok(FoldRead::Ready(None)),
            },
            (
                Isa::X64,
                Operation::X64Call {
                    target: Operand::Memory(address),
                },
            ) => match address.constant() {
                Some((address, _)) => match Self::fold_bytes(space, address, 8)? {
                    FoldRead::WatchSuspend(range) => Ok(FoldRead::WatchSuspend(range)),
                    FoldRead::Ready(bytes) => {
                        Ok(FoldRead::Ready(bytes.and_then(|bytes| {
                            Reads::new(vec![(address, bytes)], None).ok()
                        })))
                    }
                },
                None => Ok(FoldRead::Ready(None)),
            },
            (
                Isa::X64,
                Operation::Exit {
                    kind: ExitKind::X64Breakpoint,
                    ..
                },
            ) if instruction.length == 1 && bridge_cache != 0 => {
                Self::fold_bridge(space, bridge_cache, instruction.pc)
            }
            _ => Ok(FoldRead::Ready(None)),
        }
    }

    /// 折叠 x64 `JMP [got]`：先读 8 字节 GOT 目标；若目标可执行且首字节为 `0xcc`，继续监视该
    /// `0xcc` 并探测直接调用缓存，穿透折叠为直达 `INTERWORK_BRIDGE_DIRECT`（区间重叠或不可监视时
    /// 安全退回仅折叠 GOT）。
    fn fold_x64_jump(
        space: &mut AddressSpace,
        bridge_cache: u64,
        got_addr: u64,
    ) -> io::Result<FoldRead<Reads>> {
        let got_bytes = match Self::fold_bytes(space, got_addr, 8)? {
            FoldRead::WatchSuspend(range) => return Ok(FoldRead::WatchSuspend(range)),
            FoldRead::Ready(Some(bytes)) => bytes,
            FoldRead::Ready(None) => return Ok(FoldRead::Ready(None)),
        };
        let target_pc = u64::from_le_bytes(got_bytes.as_ref().try_into().expect("8-byte GOT"));
        if bridge_cache != 0
            && target_pc >> 47 == 0
            && !space.is_native_code(target_pc)?
            && space
                .mapping(target_pc)?
                .is_some_and(|mapping| mapping.protection & libc::PROT_EXEC != 0)
            && space.read_code(target_pc, 1).ok().as_deref() == Some(&[0xcc])
        {
            let int3_bytes = match Self::fold_bytes(space, target_pc, 1)? {
                FoldRead::WatchSuspend(range) => return Ok(FoldRead::WatchSuspend(range)),
                FoldRead::Ready(bytes) => bytes,
            };
            if let Some(int3_bytes) = int3_bytes
                && int3_bytes.as_ref() == [0xcc]
            {
                let bridge_reads = match Self::fold_bridge(space, bridge_cache, target_pc)? {
                    FoldRead::WatchSuspend(range) => return Ok(FoldRead::WatchSuspend(range)),
                    FoldRead::Ready(reads) => reads,
                };
                if let Some(bridge_reads) = bridge_reads {
                    let mut segments = Vec::with_capacity(2 + bridge_reads.segments().len());
                    segments.push((got_addr, Arc::clone(&got_bytes)));
                    segments.push((target_pc, int3_bytes));
                    segments.extend(
                        bridge_reads
                            .segments()
                            .iter()
                            .map(|segment| (segment.start(), Arc::from(segment.bytes()))),
                    );
                    if let Ok(reads) = Reads::new(segments, bridge_reads.bridge()) {
                        return Ok(FoldRead::Ready(Some(reads)));
                    }
                }
            }
        }
        Ok(FoldRead::Ready(
            Reads::new(vec![(got_addr, got_bytes)], None).ok(),
        ))
    }

    /// 去写后读到的 length 字节；不能折叠时为 None，需要暂停写监视时返回 `WatchSuspend`。
    fn fold_bytes(
        space: &mut AddressSpace,
        address: u64,
        length: usize,
    ) -> io::Result<FoldRead<Arc<[u8]>>> {
        let Some(end) = address.checked_add(length as u64) else {
            return Ok(FoldRead::Ready(None));
        };
        if space.data_needs_watch_suspend(address..end)? {
            return Ok(FoldRead::WatchSuspend(address..end));
        }
        if !space.watch_data(address..end)? {
            return Ok(FoldRead::Ready(None));
        }
        Ok(FoldRead::Ready(
            space
                .read_source_bytes(address, length)
                .ok()
                .filter(|bytes| bytes.len() == length)
                .map(Into::into),
        ))
    }

    /// 与 bridge 汇编相同，从 `(pc >> 2)` 的槽起探测到 pc 的条目、空槽或探测上限。
    /// 探测过的槽全部计入读取：没有条目时产物仍查缓存，登记写入使它重新编译。
    fn fold_bridge(space: &mut AddressSpace, cache: u64, pc: u64) -> io::Result<FoldRead<Reads>> {
        let size = size_of::<ExecutionBridge>();
        let mut reads = Vec::with_capacity(EXECUTION_BRIDGE_PROBES);
        let mut bridge = None;
        for probe in 0..EXECUTION_BRIDGE_PROBES as u64 {
            let index = ((pc >> 2) + probe) & (EXECUTION_BRIDGE_SLOTS as u64 - 1);
            let address = cache + index * size as u64;
            let bytes = match Self::fold_bytes(space, address, size)? {
                FoldRead::WatchSuspend(range) => return Ok(FoldRead::WatchSuspend(range)),
                FoldRead::Ready(Some(bytes)) => bytes,
                FoldRead::Ready(None) => return Ok(FoldRead::Ready(None)),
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
        Ok(FoldRead::Ready(Reads::new(reads, bridge).ok()))
    }
}

#[cfg(test)]
mod tests;
