//! 仅在真实 native 位移越界时扩展条件分支；计划只活到这次编译结束。
use crate::backend::{CompileError, Compiler};
use dynasm::dynasm;
use dynasmrt::{DynamicLabel, DynasmApi, DynasmLabelApi};
use std::collections::BTreeSet;

pub(in crate::backend) struct BranchSite {
    offset: u32,
    target: DynamicLabel,
    bits: u8,
}

pub(in crate::backend) enum BranchLayout {
    Short,
    Long,
    Compact(BTreeSet<usize>),
}

impl BranchLayout {
    fn is_long(&self, index: usize) -> bool {
        match self {
            Self::Short => false,
            Self::Long => true,
            Self::Compact(sites) => sites.contains(&index),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum ConditionalBranch {
    Flags(u8),
    Zero {
        register: u8,
        wide: bool,
        nonzero: bool,
    },
    Bit {
        register: u8,
        bit: u8,
        nonzero: bool,
    },
}

impl ConditionalBranch {
    fn inverse(self) -> Self {
        match self {
            Self::Flags(condition) => Self::Flags(condition ^ 1),
            Self::Zero {
                register,
                wide,
                nonzero,
            } => Self::Zero {
                register,
                wide,
                nonzero: !nonzero,
            },
            Self::Bit {
                register,
                bit,
                nonzero,
            } => Self::Bit {
                register,
                bit,
                nonzero: !nonzero,
            },
        }
    }

    #[expect(
        clippy::useless_conversion,
        reason = "dynasm dynamic register operands generate conversions"
    )]
    fn emit(self, compiler: &mut Compiler, target: DynamicLabel) {
        match self {
            Self::Flags(condition) => match condition {
                0 => dynasm!(compiler.code; .arch aarch64; b.eq =>target),
                1 => dynasm!(compiler.code; .arch aarch64; b.ne =>target),
                2 => dynasm!(compiler.code; .arch aarch64; b.cs =>target),
                3 => dynasm!(compiler.code; .arch aarch64; b.cc =>target),
                4 => dynasm!(compiler.code; .arch aarch64; b.mi =>target),
                5 => dynasm!(compiler.code; .arch aarch64; b.pl =>target),
                6 => dynasm!(compiler.code; .arch aarch64; b.vs =>target),
                7 => dynasm!(compiler.code; .arch aarch64; b.vc =>target),
                8 => dynasm!(compiler.code; .arch aarch64; b.hi =>target),
                9 => dynasm!(compiler.code; .arch aarch64; b.ls =>target),
                10 => dynasm!(compiler.code; .arch aarch64; b.ge =>target),
                11 => dynasm!(compiler.code; .arch aarch64; b.lt =>target),
                12 => dynasm!(compiler.code; .arch aarch64; b.gt =>target),
                13 => dynasm!(compiler.code; .arch aarch64; b.le =>target),
                _ => unreachable!("conditional native condition"),
            },
            Self::Zero {
                register,
                wide,
                nonzero,
            } => match (wide, nonzero) {
                (true, false) => dynasm!(compiler.code; .arch aarch64; cbz X(register), =>target),
                (true, true) => dynasm!(compiler.code; .arch aarch64; cbnz X(register), =>target),
                (false, false) => dynasm!(compiler.code; .arch aarch64; cbz W(register), =>target),
                (false, true) => dynasm!(compiler.code; .arch aarch64; cbnz W(register), =>target),
            },
            Self::Bit {
                register,
                bit,
                nonzero,
            } => {
                if nonzero {
                    dynasm!(compiler.code; .arch aarch64; tbnz X(register), u32::from(bit), =>target);
                } else {
                    dynasm!(compiler.code; .arch aarch64; tbz X(register), u32::from(bit), =>target);
                }
            }
        }
    }
}

impl Compiler {
    pub(super) fn conditional_branch(
        &mut self,
        condition: ConditionalBranch,
        target: DynamicLabel,
    ) {
        let index = self.branch_sites.len();
        self.branch_sites.push(BranchSite {
            offset: self.offset(),
            target,
            bits: if matches!(condition, ConditionalBranch::Bit { .. }) {
                14
            } else {
                19
            },
        });
        if self.branch_layout.is_long(index) {
            let next = self.code.new_dynamic_label();
            condition.inverse().emit(self, next);
            dynasm!(self.code; .arch aarch64; b =>target; =>next);
        } else {
            condition.emit(self, target);
        }
    }

    fn branch_fits(&self, index: usize, site: &BranchSite) -> Result<bool, CompileError> {
        let target = self
            .code
            .labels()
            .resolve_dynamic(site.target)
            .map_err(|error| CompileError::Relocation(error.to_string()))?;
        let mut delta = target.0 as i64 - i64::from(site.offset);
        if delta > 0 && self.branch_layout.is_long(index) {
            // 判断改成短形后的跨度：前向目标同时前移自身删掉的四字节。
            // 其余分支仍保留全长上界；后向目标不受自身删字影响。
            delta -= 4;
        }
        let limit = 1i64 << (site.bits + 1);
        Ok((-limit..limit).contains(&delta))
    }

    /// 按短形发射的分支都在跨度内。
    pub(in crate::backend) fn branches_fit(&self) -> Result<bool, CompileError> {
        for (index, site) in self.branch_sites.iter().enumerate() {
            if !self.branch_layout.is_long(index) && !self.branch_fits(index, site)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(in crate::backend) fn required_long_branches(
        &self,
    ) -> Result<BTreeSet<usize>, CompileError> {
        let mut sites = BTreeSet::new();
        for (index, site) in self.branch_sites.iter().enumerate() {
            if !self.branch_fits(index, site)? {
                sites.insert(index);
            }
        }
        Ok(sites)
    }
}
