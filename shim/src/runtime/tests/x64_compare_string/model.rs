use crate::ir::{CompareRepeat, CompareStringKind};

#[derive(Clone)]
pub(super) struct Model {
    pub rax: u64,
    pub rcx: u64,
    pub rsi: u64,
    pub rdi: u64,
    pub flags: u64,
    pub memory: Vec<u8>,
}

fn read(memory: &[u8], address: u64, width: usize) -> u64 {
    let mut bytes = [0u8; 8];
    bytes[..width].copy_from_slice(&memory[address as usize..address as usize + width]);
    u64::from_le_bytes(bytes)
}

fn advance(pointer: u64, step: i64, address32: bool) -> u64 {
    if address32 {
        (pointer as u32).wrapping_add(step as u32) as u64
    } else {
        pointer.wrapping_add(step as u64)
    }
}

fn subtract(left: u64, right: u64, width: usize, old: u64) -> u64 {
    let bits = (width * 8) as u32;
    let mask = if bits == 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    };
    let sign = 1u64 << (bits - 1);
    let (a, b) = (left & mask, right & mask);
    let result = a.wrapping_sub(b) & mask;
    let carry = a < b;
    let overflow = ((a ^ b) & (a ^ result) & sign) != 0;
    (old & !0x8d5)
        | u64::from(carry)
        | (u64::from((result as u8).count_ones().is_multiple_of(2)) << 2)
        | (u64::from((a ^ b ^ result) & 16 != 0) << 4)
        | (u64::from(result == 0) << 6)
        | (u64::from(result & sign != 0) << 7)
        | (u64::from(overflow) << 11)
}

pub(super) fn run(
    kind: CompareStringKind,
    width: usize,
    repeat: Option<CompareRepeat>,
    address32: bool,
    df: bool,
    iterations: Option<usize>,
    mut model: Model,
) -> Model {
    let count = if repeat.is_some() {
        if address32 {
            model.rcx as u32 as u64
        } else {
            model.rcx
        }
    } else {
        1
    };
    let count = iterations.map_or(count, |limit| count.min(limit as u64));
    let step = if df { -(width as i64) } else { width as i64 };
    for _ in 0..count {
        let (left, right) = match kind {
            CompareStringKind::Compare => (
                read(&model.memory, model.rsi, width),
                read(&model.memory, model.rdi, width),
            ),
            CompareStringKind::Scan => (model.rax, read(&model.memory, model.rdi, width)),
        };
        model.flags = subtract(left, right, width, model.flags);
        match kind {
            CompareStringKind::Compare => {
                model.rsi = advance(model.rsi, step, address32);
                model.rdi = advance(model.rdi, step, address32);
            }
            CompareStringKind::Scan => model.rdi = advance(model.rdi, step, address32),
        }
        if let Some(mode) = repeat {
            model.rcx = if address32 {
                (model.rcx as u32).wrapping_sub(1) as u64
            } else {
                model.rcx.wrapping_sub(1)
            };
            let equal = model.flags & 0x40 != 0;
            if (mode == CompareRepeat::Equal && !equal)
                || (mode == CompareRepeat::NotEqual && equal)
            {
                break;
            }
        }
    }
    model
}
