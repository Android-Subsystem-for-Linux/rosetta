//! 冷编译的保守常量传播。只依赖指令和逻辑 PC,不读取 task/线程现场。
#![forbid(unsafe_code)]
use crate::isa::{Action, Branch, Decoded, Reg};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Known {
    pub value: u64,
    /// 随块的逻辑 PC 同步重定位。相同数值但不同来源不能在合流时
    /// 合并;MOVK/W 截断等非线性变换也不能保留这个性质。
    pub relative: bool,
}
impl Known {
    fn absolute(value: u64) -> Self {
        Self {
            value,
            relative: false,
        }
    }
}
pub(super) type Facts = [Option<Known>; 31];

pub(super) fn transfer(mut facts: Facts, instruction: &Decoded) -> Facts {
    match instruction.action {
        Action::PcRelative { rd, value } => set(
            &mut facts,
            rd,
            Some(Known {
                value,
                relative: true,
            }),
        ),
        Action::TpidrReadOnly(rd) => set(&mut facts, rd, Some(Known::absolute(0))),
        Action::Hint | Action::InvertCarry | Action::Cache { .. } | Action::TpidrWrite(_) => {}
        Action::Branch(branch) => {
            if matches!(
                branch,
                Branch::Direct { link: true, .. }
                    | Branch::Indirect { link: true, .. }
                    | Branch::Authenticated { link: true, .. }
            ) {
                set(
                    &mut facts,
                    Reg::LR,
                    Some(Known {
                        value: instruction.pc.wrapping_add(4),
                        relative: true,
                    }),
                );
            }
        }
        Action::Verbatim => {
            let word = instruction.word;
            let rd = Reg::new((word & 31) as u8).unwrap();
            let wide = word >> 31 != 0;
            let width = |value: u64| if wide { value } else { u64::from(value as u32) };
            if word & 0x1f800000 == 0x12800000 {
                let shift = ((word >> 21) & 3) * 16;
                let value = u64::from((word >> 5) & 0xffff) << shift;
                let result = match (word >> 29) & 3 {
                    0 => Some(Known::absolute(width(!value))), // MOVN
                    2 => Some(Known::absolute(width(value))),  // MOVZ
                    3 => get(&facts, rd).filter(|old| !old.relative).map(|old| {
                        Known::absolute(width((old.value & !(0xffffu64 << shift)) | value))
                    }),
                    _ => None,
                };
                set(&mut facts, rd, result);
            } else if word & 0x1f800000 == 0x11000000 && (word >> 5) & 31 != 31 {
                let rn = Reg::new(((word >> 5) & 31) as u8).unwrap();
                let value =
                    u64::from((word >> 10) & 0xfff) << if word & (1 << 22) != 0 { 12 } else { 0 };
                let result = get(&facts, rn)
                    .filter(|source| wide || !source.relative)
                    .map(|source| Known {
                        value: width(if word & (1 << 30) != 0 {
                            source.value.wrapping_sub(value)
                        } else {
                            source.value.wrapping_add(value)
                        }),
                        relative: source.relative,
                    });
                set(&mut facts, rd, result);
            } else if word & 0x7fe0ffe0 == 0x2a0003e0 {
                let rm = Reg::new(((word >> 16) & 31) as u8).unwrap();
                let result = get(&facts, rm)
                    .filter(|source| wide || !source.relative)
                    .map(|source| Known {
                        value: width(source.value),
                        relative: source.relative,
                    });
                set(&mut facts, rd, result);
            } else {
                forget_touched(&mut facts, instruction);
            }
        }
        _ => forget_touched(&mut facts, instruction),
    }
    facts
}

fn get(facts: &Facts, reg: Reg) -> Option<Known> {
    if reg == Reg::ZERO {
        Some(Known::absolute(0))
    } else {
        facts[reg.index() as usize]
    }
}
fn set(facts: &mut Facts, reg: Reg, value: Option<Known>) {
    if reg != Reg::ZERO {
        facts[reg.index() as usize] = value;
    }
}
fn forget_touched(facts: &mut Facts, instruction: &Decoded) {
    for (index, value) in facts.iter_mut().enumerate() {
        if instruction.touches.contains(Reg::new(index as u8).unwrap()) {
            *value = None;
        }
    }
}

/// 一个前驱不知道或两个前驱不同,合流值就不知道。不能以首次到达
/// 路径的值覆盖后来路径,否则动态分支可能被错误地固化。
pub(super) fn merge(current: &mut Facts, incoming: Facts) -> bool {
    let old = *current;
    for (value, new) in current.iter_mut().zip(incoming) {
        if *value != new {
            *value = None;
        }
    }
    *current != old
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::isa;
    #[test]
    fn width_and_shift_are_preserved_and_unknown_writes_forget_facts() {
        let mut facts = [None; 31];
        for word in [0xd2a00025, 0xf2800065, 0x914004a5, 0xaa0503e6] {
            facts = transfer(facts, &isa::decode(word, 0));
        }
        assert_eq!(facts[5], Some(Known::absolute(0x11003)));
        assert_eq!(facts[6], facts[5]);
        facts[5] = Some(Known::absolute(0xffff000000011003));
        facts = transfer(facts, &isa::decode(0x110000a5, 0));
        assert_eq!(facts[5], Some(Known::absolute(0x11003)));
        facts = transfer(facts, &isa::decode(0xf9400025, 0));
        assert_eq!(facts[5], None);
    }
    #[test]
    fn conflicts_and_unknown_predecessors_drop_the_target() {
        let mut first = [None; 31];
        first[5] = Some(Known::absolute(0x10000));
        let mut second = first;
        second[5] = Some(Known::absolute(0x10004));
        assert!(merge(&mut first, second));
        assert_eq!(first[5], None);
        assert!(!merge(&mut first, [None; 31]));
    }
    #[test]
    fn equal_values_with_different_relocation_provenance_do_not_merge() {
        let mut relative = [None; 31];
        relative[5] = Some(Known {
            value: 0x10000,
            relative: true,
        });
        let mut absolute = relative;
        absolute[5] = Some(Known::absolute(0x10000));
        assert!(merge(&mut relative, absolute));
        assert_eq!(relative[5], None);
        let mut facts = [None; 31];
        facts[5] = Some(Known {
            value: 0x10000,
            relative: true,
        });
        assert_eq!(transfer(facts, &isa::decode(0x110000a5, 0))[5], None);
        assert_eq!(transfer(facts, &isa::decode(0xf2800065, 0))[5], None);
    }
}
