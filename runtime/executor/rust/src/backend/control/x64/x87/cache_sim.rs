//! 块内 x87 `f64` 寄存器缓存的静态栈深与寄存器置换模拟器（`d20..d27`）。
use crate::{ir::*, recovery::X87CacheState};

#[derive(Clone, Copy, PartialEq, Eq)]
enum SlotState {
    Unknown,
    InitialUnloaded,
    CleanLoaded,
    Dirty,
    Empty,
}

#[derive(Clone)]
pub(super) struct CacheSim {
    push_delta: i8,
    perm: [u8; 8],
    slots: [SlotState; 8],
    pub(super) need_empty_mask: u8,
    pub(super) need_nonempty_mask: u8,
    pub(super) need_load_mask: u8,
    clear_c1: bool,
}

impl CacheSim {
    pub(super) fn new() -> Self {
        Self {
            push_delta: 0,
            perm: [20, 21, 22, 23, 24, 25, 26, 27],
            slots: [SlotState::Unknown; 8],
            need_empty_mask: 0,
            need_nonempty_mask: 0,
            need_load_mask: 0,
            clear_c1: false,
        }
    }

    pub(super) fn push_delta(&self) -> i8 {
        self.push_delta
    }

    pub(super) fn clear_c1(&self) -> bool {
        self.clear_c1
    }

    pub(super) fn slot_of(&self, logical: i32) -> usize {
        (logical - i32::from(self.push_delta)).rem_euclid(8) as usize
    }

    pub(super) fn reg_of_slot(&self, slot: usize) -> u8 {
        self.perm[slot]
    }

    fn require_live(&mut self, slot: usize, need_value: bool) -> bool {
        match self.slots[slot] {
            SlotState::Empty => false,
            SlotState::Unknown => {
                self.need_nonempty_mask |= 1u8 << slot;
                if need_value {
                    self.need_load_mask |= 1u8 << slot;
                    self.slots[slot] = SlotState::CleanLoaded;
                } else {
                    self.slots[slot] = SlotState::InitialUnloaded;
                }
                true
            }
            SlotState::InitialUnloaded => {
                if need_value {
                    self.need_load_mask |= 1u8 << slot;
                    self.slots[slot] = SlotState::CleanLoaded;
                }
                true
            }
            SlotState::CleanLoaded | SlotState::Dirty => true,
        }
    }

    fn require_empty_for_push(&mut self, slot: usize) -> bool {
        match self.slots[slot] {
            SlotState::Unknown => {
                self.need_empty_mask |= 1u8 << slot;
                self.slots[slot] = SlotState::Empty;
                true
            }
            SlotState::Empty => true,
            SlotState::InitialUnloaded | SlotState::CleanLoaded | SlotState::Dirty => false,
        }
    }

    pub(super) fn snapshot(&self) -> X87CacheState {
        let mut empty_mask = 0u8;
        let mut dirty_regs = 0u32;
        for r in 0..8usize {
            match self.slots[r] {
                SlotState::Empty => {
                    if (self.need_empty_mask >> r) & 1 == 0 {
                        empty_mask |= 1u8 << r;
                    }
                }
                SlotState::Dirty => {
                    let nibble = u32::from(self.perm[r] - 19);
                    debug_assert!((1..=8).contains(&nibble));
                    dirty_regs |= nibble << (r * 4);
                }
                SlotState::Unknown | SlotState::InitialUnloaded | SlotState::CleanLoaded => {}
            }
        }
        X87CacheState {
            push_delta: self.push_delta.rem_euclid(8),
            empty_mask,
            clear_c1: self.clear_c1,
            dirty_regs,
        }
    }

    /// 按单条可缓存 x87 指令更新逻辑栈与寄存器映射；遇到潜在栈溢出/下溢返回 false。
    pub(super) fn step(&mut self, op: &X87Operation) -> bool {
        if self.push_delta.abs() >= 64 {
            return false;
        }
        match *op {
            X87Operation::Load { source } => self.step_load(source),
            X87Operation::Store { destination, pop } => self.step_store(destination, pop),
            X87Operation::StoreInteger { pop, .. } => self.step_store_integer(pop),
            X87Operation::Binary {
                destination,
                source,
                pop,
                ..
            } => self.step_binary(destination, source, pop),
            X87Operation::SquareRoot => {
                let top = self.slot_of(0);
                if !self.require_live(top, true) {
                    return false;
                }
                self.slots[top] = SlotState::Dirty;
                self.clear_c1 = true;
                true
            }
            X87Operation::Compare { other, pop, .. } => self.step_compare(other, pop),
            X87Operation::Exchange { other } => self.step_exchange(other),
            X87Operation::Sign { .. } => {
                let top = self.slot_of(0);
                if !self.require_live(top, true) {
                    return false;
                }
                self.slots[top] = SlotState::Dirty;
                true
            }
            X87Operation::Free { index, pop } => {
                let target = self.slot_of(i32::from(index & 7));
                self.slots[target] = SlotState::Empty;
                if pop {
                    self.push_delta -= 1;
                }
                true
            }
            _ => false,
        }
    }

    fn step_load(&mut self, source: X87Source) -> bool {
        if let X87Source::Stack(idx) = source
            && !self.require_live(self.slot_of(i32::from(idx & 7)), true)
        {
            return false;
        }
        let dst = self.slot_of(-1);
        if !self.require_empty_for_push(dst) {
            return false;
        }
        self.push_delta += 1;
        self.slots[dst] = SlotState::Dirty;
        true
    }

    fn step_store(&mut self, destination: X87Destination, pop: bool) -> bool {
        let top = self.slot_of(0);
        let need_val = !matches!(destination, X87Destination::Stack(0));
        if !self.require_live(top, need_val) {
            return false;
        }
        if let X87Destination::Stack(idx) = destination
            && (idx & 7) != 0
        {
            let dst = self.slot_of(i32::from(idx & 7));
            self.slots[dst] = SlotState::Dirty;
        }
        if pop {
            self.slots[top] = SlotState::Empty;
            self.push_delta -= 1;
        }
        true
    }

    fn step_store_integer(&mut self, pop: bool) -> bool {
        let top = self.slot_of(0);
        if !self.require_live(top, true) {
            return false;
        }
        self.clear_c1 = true;
        if pop {
            self.slots[top] = SlotState::Empty;
            self.push_delta -= 1;
        }
        true
    }

    fn step_compare(&mut self, other: X87Source, pop: u8) -> bool {
        let top = self.slot_of(0);
        if !self.require_live(top, true) {
            return false;
        }
        if let X87Source::Stack(idx) = other
            && !self.require_live(self.slot_of(i32::from(idx & 7)), true)
        {
            return false;
        }
        for i in 0..i32::from(pop) {
            if !self.require_live(self.slot_of(i), false) {
                return false;
            }
        }
        self.clear_c1 = true;
        for i in 0..i32::from(pop) {
            let slot = self.slot_of(i);
            self.slots[slot] = SlotState::Empty;
        }
        self.push_delta -= pop as i8;
        true
    }

    fn step_binary(&mut self, destination: u8, source: X87Source, pop: bool) -> bool {
        let dst = self.slot_of(i32::from(destination & 7));
        if !self.require_live(dst, true) {
            return false;
        }
        if let X87Source::Stack(src_idx) = source
            && !self.require_live(self.slot_of(i32::from(src_idx & 7)), true)
        {
            return false;
        }
        let top = self.slot_of(0);
        if pop && !self.require_live(top, false) {
            return false;
        }
        self.slots[dst] = SlotState::Dirty;
        self.clear_c1 = true;
        if pop {
            self.slots[top] = SlotState::Empty;
            self.push_delta -= 1;
        }
        true
    }

    fn step_exchange(&mut self, other: u8) -> bool {
        let r0 = self.slot_of(0);
        let idx = other & 7;
        if idx == 0 {
            return self.require_live(r0, false);
        }
        let r1 = self.slot_of(i32::from(idx));
        if !self.require_live(r0, true) || !self.require_live(r1, true) {
            return false;
        }
        self.perm.swap(r0, r1);
        self.slots[r0] = SlotState::Dirty;
        self.slots[r1] = SlotState::Dirty;
        true
    }
}
