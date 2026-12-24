//! 当前调用的 native 门；控制字指针只借用到宿主现场恢复完成。
use super::*;
use crate::{
    runtime::{JumpTables, Stop, atomic_sync},
    source::Isa,
    state::NativeControl,
};
use std::sync::Arc;

impl Registration {
    pub(in crate::runtime) fn exclusive(&self) -> io::Result<super::super::atomic_sync::Exclusive> {
        self.atomic.exclusive()
    }

    /// # Safety
    /// 产物、Frame、窗口和可选跳转表须保持存活；表内全部入口属于同一 Code，
    /// 调用方持有其执行许可。exclusive只由持有排他许可的调用传入。
    #[inline]
    pub(in crate::runtime) unsafe fn execute(
        &mut self,
        executable: &Executable,
        frame: &mut Frame,
        address: u64,
        exclusive: bool,
        tables: Option<&JumpTables>,
        need_isb: bool,
    ) -> io::Result<Option<Stop>> {
        let error = self.slot().error.load(Ordering::Acquire);
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error));
        }
        self.ensure_atomic_wake()?;
        static CONSERVATIVE_X64_FEATURES: AtomicU32 =
            AtomicU32::new((Frame::X64_FEATURE_YMM | Frame::X64_FEATURE_X87) as u32);
        let forget_before = tables.map(|_| super::super::native::LookupCache::forget_epoch());
        let (lookup, return_cache) = match tables {
            Some(tables) => self.lookup.bases(tables.id())?,
            None => super::super::native::LookupCache::empty(),
        };
        frame.lookup = lookup;
        frame.return_cache = return_cache;
        let original_x64_features = frame.x64_features;
        if original_x64_features == 0 {
            frame.x64_features = std::ptr::from_ref(&CONSERVATIVE_X64_FEATURES) as u64;
        }
        let slot = self.slot();
        if frame.isa().is_x86_family() && !atomic_sync::is_x64_enabled() {
            atomic_sync::enable_x64();
        }
        // Hosted 模式下在 /dev/xta64 映射前不会执行 x86/x64，可跳过读槽同步；
        // 独立入口（tables == None）无 RunControl 排空屏障，保持读槽同步以兼容混合测试。
        let entered_atomic = !exclusive && (tables.is_none() || atomic_sync::is_x64_enabled());
        if entered_atomic {
            self.atomic.enter()?;
        }
        let target = executable.target();
        // gate 可在本次调用内切换 ISA：入场方式只由 A64 目标的 DIT 决定，x86/x64
        // 入场时 DIT 取 RFLAGS/EFLAGS 第 24 位（恒 0），离场后的 PSTATE 按最终 ISA 合并。
        let dit = target.guest_a64().dit();
        frame.pending = std::ptr::from_ref(&slot.pending) as u64;
        frame.helpers = asm::helpers();
        frame.exit_code = 0;
        frame.tables = tables.map_or([0; Isa::COUNT], |tables| {
            [Isa::A64, Isa::X64, Isa::X86].map(|isa| tables.root(isa))
        });
        let active = Active {
            mapping: Arc::as_ptr(&executable.mapping),
            dit,
            frame,
            pending: UnsafeCell::new(None),
            failed: UnsafeCell::new(None),
        };
        let entry = NativeControl {
            atomic_exclusive: u64::from(exclusive),
        };
        slot.active
            .store((&active as *const Active).cast_mut(), Ordering::Release);
        // SAFETY: 本栈帧保留Active和NativeControl，发布产物已核对目标特性；同步信号可恢复。
        let pstate = unsafe { asm::enter(active.frame, address, dit, &entry, need_isb) };
        if entered_atomic {
            self.atomic.release();
        }
        slot.active.store(std::ptr::null_mut(), Ordering::Release);
        frame.x64_features = original_x64_features;
        // SAFETY: native已返回且active已撤下，同线程handler不再改写本次结果。
        if let Some(error) = unsafe { *active.failed.get() } {
            return Err(io::Error::other(error));
        }
        // SAFETY: 本线程仍处于外层调用的执行许可内，pending.executable 指向活产物。
        let fault = if let Some(pending) = unsafe { (*active.pending.get()).take() } {
            if let Some(before) = forget_before {
                // 与 LookupCache::forget 的 SeqCst 屏障配对，防止中断落在 table_exit
                // 写回 !PC 与重读校验之间时残留已被撤下的缓存项。
                std::sync::atomic::fence(Ordering::SeqCst);
                if super::super::native::LookupCache::forget_epoch() != before {
                    self.lookup.invalidate()?;
                }
            }
            unsafe { self.finish_recovery(&pending, frame) }.map_err(io::Error::other)?
        } else if pstate == asm::INTERRUPTED && frame.exit_code != 0 {
            // SAFETY: 本线程仍处于外层调用的执行许可内，exit_code 保存本次刚离开的活产物内续点 PC。
            unsafe { self.recover_helper_abort(executable, frame) }?
        } else {
            None
        };
        let error = self.slot().error.load(Ordering::Acquire);
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error));
        }
        // A64 离场（含故障/中断恢复）会将 A64 硬件 q16..q31 存入 Frame.q[16..32]，须标记 YMM 脏。
        if frame.isa() == Isa::A64 {
            frame.x64_dirty |= u32::from(Frame::X64_DIRTY_YMM);
        }
        if let Some(fault) = fault {
            return Ok(Some(Stop::Fault(fault)));
        }
        if pstate == asm::INTERRUPTED {
            return Ok(Some(Stop::Interrupted));
        }
        if frame.isa() == Isa::A64 {
            frame.merge_a64_pstate(pstate, target.a64_pstate_mask());
        }
        Ok(None)
    }

    /// 冷路径 Helper 跳板在 `shim_helper_window` 捕获待处理控制通知后，按精确 Arena 续点恢复现场。
    ///
    /// # Safety
    /// 调用方仍持有与本次原生执行相同的执行许可，`executable.mapping` 指向的活产物不可变存活。
    #[cold]
    #[inline(never)]
    unsafe fn recover_helper_abort(
        &mut self,
        executable: &Executable,
        frame: &mut Frame,
    ) -> io::Result<Option<Fault>> {
        let native_pc = std::mem::take(&mut frame.exit_code);
        // SAFETY: 同调用契约，mapping 在当前执行许可内保持存活。
        let Some((owner, offset)) = (unsafe { executable.mapping.owner(native_pc) }) else {
            return Err(io::Error::other(format!(
                "helper abort PC {native_pc:#x} outside active mapping"
            )));
        };
        let mut native = crate::recovery::NativeState {
            gpr: frame.gpr,
            sp: frame.sp.wrapping_add(frame.window_base),
            pc: native_pc,
            flags: frame.flags,
            q: frame.q,
            fpcr: frame.fpcr,
            fpsr: frame.fpsr,
            syndrome: None,
        };
        if frame.isa().is_x86_family() {
            native.gpr[19..23].copy_from_slice(&frame.deferred);
        }
        let pending = PendingRecovery {
            executable: owner,
            offset,
            native,
            kind: RecoveryKind::Interrupt,
        };
        // SAFETY: owner 属于当前活跃的 executable.mapping，整个执行许可内不可变存活。
        unsafe { self.finish_recovery(&pending, frame) }.map_err(io::Error::other)
    }
}
