//! 16 KiB 宿主 Soft-MMU 慢路径分发、Mixed 宿主页去优化与线程私有单步执行。
use super::*;

impl State {
    pub(super) fn resolve_native_outcome<'q>(
        &'q self,
        context: &mut Context<'_, 'q>,
        execution: &mut ExecutionThread,
        outcome: NativeOutcome,
        written: &mut Option<u64>,
    ) -> io::Result<StepOutcome> {
        match outcome {
            NativeOutcome::Stop(stop) => Ok(StepOutcome::Stopped(stop)),
            NativeOutcome::AliasRetry => {
                if let Some(stop) = context.poll_interrupt(execution, &self.control)? {
                    Ok(StepOutcome::Stopped(stop))
                } else {
                    Ok(StepOutcome::Continue)
                }
            }
            NativeOutcome::AliasBusRetry => {
                self.execute_single_step_soft_mmu(context, execution, written)
            }
            NativeOutcome::SoftMmuTrap { kind, guest_ea } => {
                self.handle_soft_mmu_trap(context, kind, guest_ea, written)
            }
            NativeOutcome::TsoUnaligned { block } => {
                self.code
                    .lock()
                    .expect("hosted code poisoned")
                    .record_tso_unaligned(block, context.frame().pc)?;
                Ok(StepOutcome::Continue)
            }
            NativeOutcome::NativeFault {
                fault,
                block_id,
                block_entry,
                block_isa,
                has_a64_exclusive,
                has_soft_mmu,
            } => self.handle_native_fault(
                context,
                execution,
                fault,
                block_id,
                block_entry,
                block_isa,
                has_a64_exclusive,
                has_soft_mmu,
                written,
            ),
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "native fault handler receives unpacked Arena block identity directly from NativeOutcome"
    )]
    fn handle_native_fault<'q>(
        &'q self,
        context: &mut Context<'_, 'q>,
        execution: &mut ExecutionThread,
        fault: Fault,
        block_id: u64,
        block_entry: u64,
        block_isa: Isa,
        has_a64_exclusive: bool,
        has_soft_mmu: bool,
        written: &mut Option<u64>,
    ) -> io::Result<StepOutcome> {
        if let Some(page) = self.code_write(&fault)? {
            *written = Some(page);
            return Ok(StepOutcome::Continue);
        }
        if Self::is_cache_maintenance_write(&fault) {
            if self.page_table_base == 0 {
                if let Some(page) = self.code_write_page(fault.address())? {
                    *written = Some(page);
                    return Ok(StepOutcome::Continue);
                }
            } else {
                let watched_non_m2 = self
                    .space
                    .lock()
                    .expect("hosted address space poisoned")
                    .watches_non_m2(fault.address());
                if watched_non_m2 {
                    return self.handle_soft_mmu_trap(
                        context,
                        SoftMmuTrapKind::CacheWrite,
                        fault.address(),
                        written,
                    );
                }
            }
        }
        const DATA_ABORT: u64 = 0x24;
        const WRITE_NOT_READ: u64 = 1 << 6;
        const CACHE_MAINTENANCE: u64 = 1 << 8;
        if self.page_table_base != 0
            && fault.signal() == libc::SIGSEGV
            && let Some(esr) = fault.syndrome
            && (esr >> 26) & 0x3f == DATA_ABORT
        {
            let is_cache = (esr & CACHE_MAINTENANCE) != 0;
            // ARMv8 对全部缓存维护指令（含只读 `IC IVAU`/`DC CVAU`）均置 `ESR.WnR=1`：
            // 仅按读权限确保 M2 别名槽驻留，再交由 `SingleStep`/`Deopt` 按精确指令语义裁决权限与记录 `ic_lines`。
            let is_write = !is_cache && (esr & WRITE_NOT_READ) != 0;
            let resolution = {
                let mut space = self.space.lock().expect("hosted address space poisoned");
                space
                    .ensure_alias_resident(fault.address(), is_write, is_cache, false)
                    .map_err(io::Error::other)?
            };
            match resolution {
                AliasResolution::WatchedWrite(_) => {
                    if let Some(page) = self.code_write_page(fault.address())? {
                        *written = Some(page);
                        return Ok(StepOutcome::Continue);
                    }
                }
                AliasResolution::NeedsEviction => {
                    context.drop_permit();
                    self.evict_alias_pool_for_access(fault.address(), is_write, is_cache)?;
                    return Ok(StepOutcome::Continue);
                }
                AliasResolution::Resident(_) => {
                    let fault_pc = context.frame().pc;
                    let (newly_deopted, already_deopted) = self
                        .code
                        .lock()
                        .expect("hosted code poisoned")
                        .handle_mixed_fault_deopt(
                            block_entry,
                            block_isa,
                            block_id,
                            fault_pc,
                            has_a64_exclusive,
                            has_soft_mmu,
                        )?;
                    if has_a64_exclusive || newly_deopted || (already_deopted && !has_soft_mmu) {
                        return Ok(StepOutcome::Continue);
                    }
                    return self.execute_single_step_soft_mmu(context, execution, written);
                }
                AliasResolution::Unmapped | AliasResolution::PermissionDenied => {}
            }
        }
        Ok(StepOutcome::Stopped(Stop::Fault(fault)))
    }

    fn handle_soft_mmu_trap<'q>(
        &'q self,
        context: &mut Context<'_, 'q>,
        kind: SoftMmuTrapKind,
        guest_ea: u64,
        written: &mut Option<u64>,
    ) -> io::Result<StepOutcome> {
        if matches!(kind, SoftMmuTrapKind::OobRead | SoftMmuTrapKind::OobWrite) {
            return Ok(StepOutcome::Stopped(Stop::Fault(
                Self::synthesize_data_abort(guest_ea, kind.is_write(), false, false),
            )));
        }
        let is_write = kind.is_write();
        let is_cache = kind.is_cache();
        let page = guest_ea & !(AddressSpace::PAGE_SIZE - 1);
        let (resolution, watched, eof_bus) = {
            let mut space = self.space.lock().expect("hosted address space poisoned");
            let res = space
                .ensure_alias_resident(guest_ea, is_write, is_cache, false)
                .map_err(io::Error::other)?;
            let watched = space.watches(page..page + AddressSpace::PAGE_SIZE);
            let eof_bus =
                matches!(res, AliasResolution::Resident(_)) && space.backing_eof_bus(guest_ea);
            (res, watched, eof_bus)
        };
        match resolution {
            AliasResolution::Unmapped => Ok(StepOutcome::Stopped(Stop::Fault(
                Self::synthesize_data_abort(guest_ea, is_write, is_cache, false),
            ))),
            AliasResolution::PermissionDenied => Ok(StepOutcome::Stopped(Stop::Fault(
                Self::synthesize_data_abort(guest_ea, is_write, is_cache, true),
            ))),
            AliasResolution::WatchedWrite(_) => {
                if let Some(page) = self.code_write_page(guest_ea)? {
                    *written = Some(page);
                }
                Ok(StepOutcome::Continue)
            }
            AliasResolution::NeedsEviction => {
                context.drop_permit();
                self.evict_alias_pool_for_access(guest_ea, is_write, is_cache)?;
                Ok(StepOutcome::Continue)
            }
            AliasResolution::Resident(host_va) => {
                if kind == SoftMmuTrapKind::CacheWrite && watched {
                    return self.finish_dc_civac(context, host_va, guest_ea);
                }
                if eof_bus {
                    return Ok(StepOutcome::Stopped(Stop::Fault(Fault::software(
                        libc::SIGBUS,
                        libc::BUS_ADRERR,
                        guest_ea,
                    ))));
                }
                Ok(StepOutcome::Continue)
            }
        }
    }

    fn evict_alias_pool_for_access(
        &self,
        guest_ea: u64,
        is_write: bool,
        is_cache: bool,
    ) -> io::Result<()> {
        let pause = self.control.suspend(|| self.notify())?;
        let mut space = self.space.lock().expect("hosted address space poisoned");
        let _ = space.evict_alias_pool_cold().map_err(io::Error::other)?;
        if is_cache && is_write {
            // M1 私有监视页上的 `DC CIVAC` 需在暂停态下直接升格 M2 以取得可写槽。
            let _ = space
                .ensure_alias_resident(guest_ea, true, true, true)
                .map_err(io::Error::other)?;
        }
        drop(space);
        pause.resume()
    }

    fn finish_dc_civac(
        &self,
        context: &mut Context<'_, '_>,
        host_va: u64,
        guest_ea: u64,
    ) -> io::Result<StepOutcome> {
        // SAFETY: 当前执行线程已安装同步信号 fixup，且 `host_va` 来自活跃驻留的可写别名槽。
        match unsafe { crate::runtime::asm::dc_civac(host_va) } {
            Ok(()) => {
                if context.frame().isa() == Isa::A64 {
                    context.frame_mut().pc = context.frame().pc.wrapping_add(4);
                }
                Ok(StepOutcome::Continue)
            }
            Err(_) => Ok(StepOutcome::Stopped(Stop::Fault(Fault::software(
                libc::SIGBUS,
                libc::BUS_ADRERR,
                guest_ea,
            )))),
        }
    }

    fn synthesize_data_abort(
        guest_ea: u64,
        is_write: bool,
        is_cache: bool,
        permission: bool,
    ) -> Fault {
        let code = if permission {
            linux_raw_sys::general::SEGV_ACCERR
        } else {
            linux_raw_sys::general::SEGV_MAPERR
        };
        let mut fault = Fault::software(libc::SIGSEGV, code as i32, guest_ea);
        let fsc = if permission { 0xf } else { 0x7 };
        fault.syndrome = Some(
            (0x24 << 26)
                | (1 << 25)
                | (u64::from(is_cache) << 8)
                | (u64::from(is_write) << 6)
                | fsc,
        );
        fault
    }

    fn compile_single_step_or_outcome(
        &self,
        pc: u64,
        isa: Isa,
    ) -> io::Result<Result<Box<crate::backend::Artifact>, StepOutcome>> {
        match self.compile_single_step_soft_mmu(pc, isa)? {
            super::source::SingleStepArtifact::Compiled(artifact) => Ok(Ok(artifact)),
            super::source::SingleStepArtifact::Unsupported => Ok(Err(StepOutcome::Stopped(
                Stop::Boundary(ExitKind::UnsupportedInstruction),
            ))),
            super::source::SingleStepArtifact::Fallback => Ok(Err(StepOutcome::Continue)),
        }
    }

    fn execute_single_step_soft_mmu<'q>(
        &'q self,
        context: &mut Context<'_, 'q>,
        execution: &mut ExecutionThread,
        written: &mut Option<u64>,
    ) -> io::Result<StepOutcome> {
        let pc = context.frame().pc;
        let isa = context.frame().isa();
        let mut artifact = match self.compile_single_step_or_outcome(pc, isa)? {
            Ok(artifact) => artifact,
            Err(outcome) => return Ok(outcome),
        };
        if artifact.needs_atomic_sync() && !crate::runtime::atomic_sync::is_enabled() {
            context.drop_permit();
            let pause = self.control.suspend(|| self.notify())?;
            crate::runtime::atomic_sync::enable();
            pause.resume()?;
        }
        loop {
            if !context.ensure_permit(&self.control)? {
                return Ok(StepOutcome::Stopping);
            }
            if let Some(stop) = context.poll_interrupt(execution, &self.control)? {
                return Ok(StepOutcome::Stopped(stop));
            }
            self.prepare_native_frame(context.frame_mut());
            // SAFETY: 当前持有 `ExecutionPermit`，窗口、PTE 表与别名池随地址空间存活。
            let outcome = unsafe {
                execution.run_single_step(
                    &artifact,
                    context.frame_mut(),
                    self.window_base,
                    self.alias_pool_range.clone(),
                )
            }?;
            match outcome {
                NativeOutcome::AliasRetry | NativeOutcome::AliasBusRetry => continue,
                NativeOutcome::TsoUnaligned { block } => {
                    self.code
                        .lock()
                        .expect("hosted code poisoned")
                        .record_tso_unaligned(block, context.frame().pc)?;
                    match self.compile_single_step_or_outcome(pc, isa)? {
                        Ok(recompiled) => {
                            artifact = recompiled;
                            continue;
                        }
                        Err(outcome) => return Ok(outcome),
                    }
                }
                NativeOutcome::SoftMmuTrap { kind, guest_ea } => {
                    match self.handle_soft_mmu_trap(context, kind, guest_ea, written)? {
                        StepOutcome::Continue => {
                            if context.frame().pc != pc {
                                *written = None;
                                return Ok(StepOutcome::Continue);
                            }
                            continue;
                        }
                        other => return Ok(other),
                    }
                }
                NativeOutcome::Stop(stop) => {
                    if matches!(stop, Stop::Boundary(_)) {
                        *written = None;
                    }
                    return Ok(StepOutcome::Stopped(stop));
                }
                NativeOutcome::NativeFault { fault, .. } => {
                    return Ok(StepOutcome::Stopped(Stop::Fault(fault)));
                }
            }
        }
    }
}
