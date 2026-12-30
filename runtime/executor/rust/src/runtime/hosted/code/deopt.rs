//! 16 KiB 宿主子页混合故障去优化跟踪、批量 SP 去优化登记与精准撤销。
use super::*;

impl Code {
    /// 同一 guest PC 命中 Mixed 子页达到该次数后升级为 `SoftMmuMode::Deopt`（过滤启动期冷故障，防止通用库函数污染）。
    pub(super) const DEOPT_THRESHOLD: u32 = 24;

    /// 记录一次 Mixed 宿主页命中；达到阈值或 `immediate == true`（A64 独占区）时将 `pc` 升级入
    /// `deopt_pcs` 并返回 `true`（本次刚完成去优化升级）。
    pub(in super::super) fn record_mixed_hit(&mut self, pc: u64, immediate: bool) -> bool {
        if self.deopt_pcs.contains(&pc) {
            return false;
        }
        if immediate {
            self.mixed_hits.remove(&pc);
            return self.deopt_pcs.insert(pc);
        }
        let count = self.mixed_hits.entry(pc).or_default();
        *count = count.saturating_add(1);
        if *count >= Self::DEOPT_THRESHOLD {
            self.mixed_hits.remove(&pc);
            return self.deopt_pcs.insert(pc);
        }
        false
    }

    /// 批量将同块内关联 PC（如 A64 同块全部 `[sp, #off]` 访存）登记入 `deopt_pcs`，返回本次新增的 PC 列表。
    pub(in super::super) fn record_deopt_pcs(&mut self, pcs: &[u64]) -> Vec<u64> {
        let mut added = Vec::new();
        for &pc in pcs {
            self.mixed_hits.remove(&pc);
            if self.deopt_pcs.insert(pc) {
                added.push(pc);
            }
        }
        added
    }

    #[inline]
    pub(in super::super) fn is_deopted(&self, pc: u64) -> bool {
        self.deopt_pcs.contains(&pc)
    }

    /// `page`（4 KiB 对齐）内是否存在已去优化的 PC，用于绕过 SHC3 前置快速缓存探测。
    pub(in super::super) fn has_deopt_in_page(&self, page: u64) -> bool {
        if self.deopt_pcs.is_empty() {
            return false;
        }
        self.deopt_pcs
            .range(page..page.saturating_add(AddressSpace::PAGE_SIZE))
            .next()
            .is_some()
    }

    #[inline]
    pub(in super::super) fn is_tso_unaligned(&self, pc: u64) -> bool {
        self.tso_unaligned_pcs.contains(&pc)
    }

    /// `page`（4 KiB 对齐）内是否存在非对齐 TSO 去优化 PC，用于绕过 SHC3 前置快速缓存探测。
    pub(in super::super) fn has_tso_unaligned_in_page(&self, page: u64) -> bool {
        if self.tso_unaligned_pcs.is_empty() {
            return false;
        }
        self.tso_unaligned_pcs
            .range(page..page.saturating_add(AddressSpace::PAGE_SIZE))
            .next()
            .is_some()
    }

    /// 按源码覆盖区间提取非对齐 TSO 去优化 PC 集合；无交集返回 `None`。
    pub(in super::super) fn tso_unaligned_plan(&self, source: &Source) -> Option<BTreeSet<u64>> {
        if self.tso_unaligned_pcs.is_empty() {
            return None;
        }
        let mut pcs = BTreeSet::new();
        for segment in source.segments() {
            for &pc in self.tso_unaligned_pcs.range(segment.start()..segment.end()) {
                pcs.insert(pc);
            }
        }
        (!pcs.is_empty()).then_some(pcs)
    }

    /// 按源码覆盖区间生成局部 Soft-MMU 去优化计划（启用块首快慢分流与 A64 块级 SP 缓存）；
    /// 无交集返回 `None`（保持 `Direct` 零开销）。
    pub(in super::super) fn soft_mmu_plan(&self, source: &Source) -> Option<SoftMmuPlan> {
        if self.deopt_pcs.is_empty() {
            return None;
        }
        let mut deopt_pcs = BTreeSet::new();
        for segment in source.segments() {
            for &pc in self.deopt_pcs.range(segment.start()..segment.end()) {
                deopt_pcs.insert(pc);
            }
        }
        (!deopt_pcs.is_empty()).then_some(SoftMmuPlan {
            deopt_pcs,
            allow_fast_slow_split: true,
            allow_sp_cache: true,
        })
    }

    /// 供同块 `[sp, #off]` 批量去优化重建当前故障产物源码；仅按 `block_id` 精确匹配现役产物。
    pub(in super::super) fn source_for_block(
        &self,
        block_entry: u64,
        block_isa: Isa,
        block_id: u64,
    ) -> Option<(Source, Target)> {
        let exec = self.entries.get(&(block_entry, block_isa))?;
        (exec.id() == block_id).then(|| (exec.reconstruct_source(), exec.target()))
    }

    /// 处理 16 KiB Mixed 宿主页原生故障去优化：累加命中计数，达到 `DEOPT_THRESHOLD`（或 A64 独占块首击）
    /// 时升级 `fault_pc`；若 `fault_pc` 为 A64 `[sp, #off]` 访存，则同步将同块全部 `[sp, #off]` PC
    /// 批量去优化并单次撤销旧产物，配合块级 SP 缓存一次重编到位。
    pub(in super::super) fn handle_mixed_fault_deopt(
        &mut self,
        block_entry: u64,
        block_isa: Isa,
        block_id: u64,
        fault_pc: u64,
        has_a64_exclusive: bool,
        has_soft_mmu: bool,
    ) -> io::Result<(bool, bool)> {
        let newly = self.record_mixed_hit(fault_pc, has_a64_exclusive);
        let already = self.is_deopted(fault_pc);
        if newly || (already && !has_soft_mmu) {
            let mut deopted = if newly { vec![fault_pc] } else { Vec::new() };
            if newly
                && block_isa == Isa::A64
                && let Some((source, target)) =
                    self.source_for_block(block_entry, block_isa, block_id)
                && let Ok(block) = Block::partial(block_entry, source, target.guest_a64())
            {
                let sp_pcs = crate::backend::collect_block_sp_access_pcs(&block);
                if sp_pcs.contains(&fault_pc) {
                    deopted.extend(self.record_deopt_pcs(&sp_pcs));
                }
            }
            self.revoke_for_deopt(block_entry, block_isa, block_id, &deopted)?;
        }
        Ok((newly, already))
    }

    /// 记录非对齐 TSO 强序访存（`SIGBUS/BUS_ADRALN`）触发的 guest PC 并精准撤下旧产物：
    /// 不污染 `rewritten`，按产物 ID 撤下故障块；若 `fault_pc` 为首次登记，则同步撤下所有覆盖
    /// `fault_pc` 的 x86 家族产物，触发带 Half-Barrier 的重编。
    pub(in super::super) fn record_tso_unaligned(
        &mut self,
        block: Option<crate::runtime::signal::TsoUnalignedBlock>,
        fault_pc: u64,
    ) -> io::Result<bool> {
        let newly = self.tso_unaligned_pcs.insert(fault_pc);
        let mut keys = Vec::new();
        if let Some(block) = block
            && self
                .entries
                .get(&(block.block_entry, block.block_isa))
                .is_some_and(|code| code.id() == block.block_id)
        {
            keys.push((block.block_entry, block.block_isa));
        }
        if newly {
            for (&key @ (_, isa), _) in
                Self::overlapping(&self.entries, fault_pc..fault_pc.saturating_add(1))
            {
                if isa.is_x86_family() && !keys.contains(&key) {
                    keys.push(key);
                }
            }
        }
        if !keys.is_empty() {
            self.withdraw_deopt_keys(keys)?;
        } else if newly {
            // 即使 entries 为空（如 SingleStep/publish_transient/flush 后），首次登记也必须
            // 推进 revision，阻止并发锁外 compile_source 发布基于旧条件的 LDAPR/STLR 或 L2 缓存产物。
            self.synchronized()?;
        }
        Ok(newly)
    }

    /// 16 KiB 去优化撤销：不污染 `rewritten`，按产物 ID 精确撤下陈旧 Direct 产物，
    /// 并撤下覆盖 `deopted_pcs`（本次新增的全部去优化 PC）的全部产物以触发带 Soft-MMU 重编。
    pub(in super::super) fn revoke_for_deopt(
        &mut self,
        block_entry: u64,
        block_isa: Isa,
        block_id: u64,
        deopted_pcs: &[u64],
    ) -> io::Result<()> {
        let mut keys = Vec::new();
        if self
            .entries
            .get(&(block_entry, block_isa))
            .is_some_and(|code| code.id() == block_id)
        {
            keys.push((block_entry, block_isa));
        }
        for &pc in deopted_pcs {
            for (&key, _) in Self::overlapping(&self.entries, pc..pc.saturating_add(1)) {
                if !keys.contains(&key) {
                    keys.push(key);
                }
            }
        }
        self.withdraw_deopt_keys(keys)
    }

    fn withdraw_deopt_keys(&mut self, keys: Vec<(u64, Isa)>) -> io::Result<()> {
        if keys.is_empty() {
            return Ok(());
        }
        let mut removed = Vec::with_capacity(keys.len());
        for key @ (entry, isa) in keys {
            if let Some(code) = self.entries.remove(&key) {
                self.admitted.remove(&key);
                removed.push((isa, entry, code));
            }
        }
        let target = self.target;
        self.arena.withdraw_batch(
            removed
                .iter()
                .map(|(isa, entry, code)| (*isa, *entry, Self::admit_entry_for(target, code))),
        );
        self.retired
            .extend(removed.into_iter().map(|(_, _, code)| code));
        self.synchronized()
    }
}
