use crate::ir::StringKind;

#[derive(Clone)]
pub(super) struct Model {
    pub rax: u64,
    pub rcx: u64,
    pub rsi: u64,
    pub rdi: u64,
    pub memory: Vec<u8>,
}

fn read(memory: &[u8], address: u64, width: usize) -> u64 {
    let mut bytes = [0u8; 8];
    bytes[..width].copy_from_slice(&memory[address as usize..address as usize + width]);
    u64::from_le_bytes(bytes)
}

fn write(memory: &mut [u8], address: u64, value: u64, width: usize) {
    memory[address as usize..address as usize + width]
        .copy_from_slice(&value.to_le_bytes()[..width]);
}

fn advance(pointer: u64, step: i64, address32: bool) -> u64 {
    if address32 {
        (pointer as u32).wrapping_add(step as u32) as u64
    } else {
        pointer.wrapping_add(step as u64)
    }
}

fn accumulator(old: u64, value: u64, width: usize) -> u64 {
    if width == 4 {
        value as u32 as u64
    } else {
        let mask = if width == 8 {
            u64::MAX
        } else {
            (1u64 << (width * 8)) - 1
        };
        (old & !mask) | (value & mask)
    }
}

pub(super) fn run(
    kind: StringKind,
    width: usize,
    repeat: bool,
    address32: bool,
    df: bool,
    iterations: Option<usize>,
    mut model: Model,
) -> Model {
    let count = if repeat {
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
        match kind {
            StringKind::Move => {
                let value = read(&model.memory, model.rsi, width);
                write(&mut model.memory, model.rdi, value, width);
                model.rsi = advance(model.rsi, step, address32);
                model.rdi = advance(model.rdi, step, address32);
            }
            StringKind::Store => {
                write(&mut model.memory, model.rdi, model.rax, width);
                model.rdi = advance(model.rdi, step, address32);
            }
            StringKind::Load => {
                let value = read(&model.memory, model.rsi, width);
                model.rax = accumulator(model.rax, value, width);
                model.rsi = advance(model.rsi, step, address32);
            }
        }
        if repeat {
            model.rcx = if address32 {
                (model.rcx as u32).wrapping_sub(1) as u64
            } else {
                model.rcx.wrapping_sub(1)
            };
        }
    }
    model
}
