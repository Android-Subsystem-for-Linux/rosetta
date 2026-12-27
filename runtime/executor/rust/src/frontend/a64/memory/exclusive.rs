//! 单/双寄存器独占与有序访存及 CLREX；不把 LSE 编码降成普通访存。

use super::{DecodeError, base, offset, register, size_width};
use crate::{ir::*, source::Isa};

pub(super) fn decode(word: u32, pc: u64) -> Result<Option<Operation>, DecodeError> {
    if word & !0xf00 == 0xd503_305f {
        return Ok(Some(Operation::ClearExclusive {
            option: ((word >> 8) & 15) as u8,
        }));
    }
    if word & 0x3f00_0000 != 0x0800_0000 {
        return Ok(None);
    }
    let unsupported = |detail: &str| DecodeError::Unsupported {
        isa: Isa::A64,
        pc,
        detail: format!("{detail}: {word:08x}"),
    };
    let size = word >> 30;
    let ordered = word & (1 << 23) != 0;
    let load = word & (1 << 22) != 0;
    let width = size_width(word);
    let data = register(word);
    let base = base(word >> 5);
    let acquire_release = word & (1 << 15) != 0;
    if word & (1 << 21) != 0 {
        if ordered || size < 2 {
            return Err(unsupported("LSE 原子访存尚未实现"));
        }
        let second = register(word >> 10);
        if load {
            // LDPOVERLAP（含两操作数均为 ZR）选择架构允许的 UNDEF；忽略 Rs。
            if data == second {
                return Ok(Some(Operation::Exit {
                    kind: ExitKind::UndefinedInstruction,
                    target: Value::Immediate(pc),
                    condition: None,
                }));
            }
            return Ok(Some(Operation::ExclusiveLoadPair {
                destinations: [data, second],
                base,
                width,
                acquire: acquire_release,
            }));
        }
        let status = register(word >> 16);
        // DATAOVERLAP / BASEOVERLAP 选择架构允许的 UNDEF；允许 sources[0] == sources[1]。
        if status == data || status == second || status == base {
            return Ok(Some(Operation::Exit {
                kind: ExitKind::UndefinedInstruction,
                target: Value::Immediate(pc),
                condition: None,
            }));
        }
        return Ok(Some(Operation::ExclusiveStorePair {
            status,
            sources: [data, second],
            base,
            width,
            release: acquire_release,
        }));
    }
    // 单寄存器 Rt2，以及 load / 非独占 store 的 Rs，是 Arm 编码图中
    // 不参与操作语义的括号 (1) 位；不拒绝这些位的非规范取值。
    if ordered {
        if !acquire_release {
            return Err(unsupported("LDLAR/STLLR 尚未实现"));
        }
        let address = MemoryAddress::Offset(offset(Value::Register(base), 0));
        return Ok(Some(if load {
            Operation::Load {
                destination: data,
                address,
                width,
                extension: LoadExtension::Zero,
                ordering: Ordering::Acquire,
            }
        } else {
            Operation::Store {
                source: Value::Register(data),
                address,
                width,
                ordering: Ordering::Release,
            }
        }));
    }
    if load {
        return Ok(Some(Operation::ExclusiveLoad {
            destination: data,
            base,
            width,
            acquire: acquire_release,
        }));
    }
    let status = register(word >> 16);
    // DATAOVERLAP / BASEOVERLAP 选择架构允许的 UNDEF。
    // status31/data31 都是 ZR，仍属于 DATAOVERLAP；base31 是 SP。
    if status == data || status == base {
        return Ok(Some(Operation::Exit {
            kind: ExitKind::UndefinedInstruction,
            target: Value::Immediate(pc),
            condition: None,
        }));
    }
    Ok(Some(Operation::ExclusiveStore {
        status,
        source: data,
        base,
        width,
        release: acquire_release,
    }))
}
