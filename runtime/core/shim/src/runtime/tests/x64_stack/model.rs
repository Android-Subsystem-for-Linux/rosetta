use super::*;

#[derive(Clone, Copy, Debug)]
pub(super) struct Address {
    pub base: Option<u8>,
    pub index: Option<(u8, u8)>,
    pub displacement: i64,
    pub address32: bool,
    pub segment: Option<usize>,
}

impl Address {
    pub fn at(offset: u64) -> Self {
        Self {
            base: None,
            index: None,
            displacement: offset as i64,
            address32: false,
            segment: None,
        }
    }

    pub fn value(self, state: &Frame, stack: u64) -> u64 {
        let register = |r: u8| if r == 4 { stack } else { state.gpr[r as usize] };
        let mut offset = self.base.map_or(0, register);
        if let Some((index, scale)) = self.index {
            offset = offset.wrapping_add(register(index).wrapping_mul(u64::from(scale)));
        }
        offset = offset.wrapping_add_signed(self.displacement);
        if self.address32 {
            offset = u64::from(offset as u32);
        }
        offset.wrapping_add(self.segment.map_or(0, |slot| state.tls[slot]))
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Source {
    Register(u8),
    Immediate(u64),
    Memory(Address),
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Destination {
    Register(u8),
    Memory(Address),
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Effect {
    Push(Source),
    Pop(Destination),
    Leave,
}

pub(super) struct Case {
    pub name: String,
    pub bytes: Vec<u8>,
    pub width: usize,
    pub effect: Effect,
    pub registers: Vec<(usize, u64)>,
    pub tls: Vec<(usize, u64)>,
}

impl Case {
    pub fn new(name: impl Into<String>, bytes: Vec<u8>, width: usize, effect: Effect) -> Self {
        Self {
            name: name.into(),
            bytes,
            width,
            effect,
            registers: Vec::new(),
            tls: Vec::new(),
        }
    }

    pub fn input(&self, mut state: Frame) -> Frame {
        state.gpr[5] = 0x10020;
        for &(register, value) in &self.registers {
            state.gpr[register] = value;
        }
        for &(slot, value) in &self.tls {
            state.tls[slot] = value;
        }
        state
    }

    pub fn read_address(&self, before: &Frame) -> Option<u64> {
        match self.effect {
            Effect::Push(Source::Memory(address)) => Some(address.value(before, before.gpr[4])),
            Effect::Push(_) => None,
            Effect::Pop(_) => Some(before.gpr[4]),
            Effect::Leave => Some(before.gpr[5]),
        }
    }

    pub fn write_address(&self, before: &Frame) -> Option<u64> {
        match self.effect {
            Effect::Push(_) => Some(before.gpr[4].wrapping_sub(self.width as u64)),
            Effect::Pop(Destination::Memory(address)) => {
                Some(address.value(before, before.gpr[4].wrapping_add(self.width as u64)))
            }
            _ => None,
        }
    }

    pub fn prepare(&self, before: &Frame, memory: &mut [u8], value: u64) {
        if let Some(address) = self.write_address(before) {
            memory[address as usize..address as usize + self.width].fill(0xa5);
        }
        if let Some(address) = self.read_address(before) {
            memory[address as usize..address as usize + self.width]
                .copy_from_slice(&value.to_le_bytes()[..self.width]);
        }
    }

    pub fn expected(&self, before: &Frame, memory: &[u8]) -> (Frame, Vec<u8>) {
        let mut state = before.clone();
        let mut bytes = memory.to_vec();
        let value = match self.effect {
            Effect::Push(Source::Register(register)) => before.gpr[register as usize],
            Effect::Push(Source::Immediate(value)) => value,
            _ => self.load(memory, self.read_address(before).unwrap()),
        };
        match self.effect {
            Effect::Push(_) => state.gpr[4] = before.gpr[4].wrapping_sub(self.width as u64),
            Effect::Pop(destination) => {
                state.gpr[4] = before.gpr[4].wrapping_add(self.width as u64);
                if let Destination::Register(register) = destination {
                    self.write_register(&mut state, register, value);
                }
            }
            Effect::Leave => {
                state.gpr[4] = before.gpr[5].wrapping_add(self.width as u64);
                self.write_register(&mut state, 5, value);
            }
        }
        if let Some(address) = self.write_address(before) {
            bytes[address as usize..address as usize + self.width]
                .copy_from_slice(&value.to_le_bytes()[..self.width]);
        }
        state.pc = PC + self.bytes.len() as u64;
        state.exit = ExitKind::Fallthrough.encode(0);
        (state, bytes)
    }

    fn load(&self, memory: &[u8], address: u64) -> u64 {
        let mut value = [0; 8];
        value[..self.width]
            .copy_from_slice(&memory[address as usize..address as usize + self.width]);
        u64::from_le_bytes(value)
    }

    fn write_register(&self, state: &mut Frame, register: u8, value: u64) {
        let mut bytes = state.gpr[register as usize].to_le_bytes();
        bytes[..self.width].copy_from_slice(&value.to_le_bytes()[..self.width]);
        state.gpr[register as usize] = u64::from_le_bytes(bytes);
    }
}
