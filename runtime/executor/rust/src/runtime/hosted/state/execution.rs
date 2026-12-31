use super::*;
use crate::{
    ir::ExitKind,
    runtime::{
        Stop,
        gate::{AccessFault, Gate},
        memory::AliasResolution,
        protocol::Context,
        signal::Fault as ExecutionFault,
    },
    state::Frame,
};
use asl_abi_shim::{ExecutionEvent, ExecutionExit};
use std::collections::HashMap;

// x16 是 enter 返回时的 AAPCS64 易失寄存器。A64 信号送达保留 x16，
// executor 因此能在第一条处理器指令前完成同一个 guest 调用的写回。
const WRITEBACK_COOKIE_TAG: u64 = 0xfffd_0000_0000_0000;
const WRITEBACK_COOKIE_MASK: u64 = 0xffff_0000_0000_0000;
const WRITEBACK_REGISTER: usize = 16;

enum GateRetry {
    Retry,
    NeedsEviction,
    Fault(ExecutionFault),
}

#[derive(Default)]
pub(super) struct Writebacks {
    sequence: u64,
    // Context 槽回收时没有通知。每槽最多保留一份，新的写回会覆盖已退出任务的旧记录。
    // 恢复同时匹配槽和 cookie，分派到其他 executor 线程也可继续。
    slots: HashMap<u32, (u64, Writeback)>,
}

struct Writeback {
    frame: Box<Frame>,
    event: ExecutionEvent,
    completion: Option<ExecutionFault>,
    address: u64,
}

impl Writebacks {
    fn insert(&mut self, id: u32, writeback: Writeback) -> io::Result<u64> {
        self.sequence += 1;
        if self.sequence & WRITEBACK_COOKIE_MASK != 0 {
            return Err(io::Error::other(
                "execution writeback cookie space exhausted",
            ));
        }
        let cookie = WRITEBACK_COOKIE_TAG | self.sequence;
        self.slots.insert(id, (cookie, writeback));
        Ok(cookie)
    }

    fn take(&mut self, id: u32, cookie: u64) -> Option<Writeback> {
        if self.slots.get(&id).is_some_and(|entry| entry.0 == cookie) {
            self.slots.remove(&id).map(|(_, writeback)| writeback)
        } else {
            None
        }
    }
}

impl State {
    fn prepare_gate_frame(&self, frame: &mut Frame) {
        frame.window_base = self.window_base;
        frame.window_size = self.window_size;
        frame.page_table = self.page_table_base;
    }

    /// 在已退还 `ExecutionPermit` 且未持有任何内部锁的前提下暂停全部执行者并淘汰冷别名槽。
    pub(super) fn evict_alias_pool_suspended(&self) -> io::Result<()> {
        let pause = self.control.suspend(|| self.notify())?;
        let mut space = self.space.lock().expect("hosted address space poisoned");
        let _ = space.evict_alias_pool_cold().map_err(io::Error::other)?;
        drop(space);
        pause.resume()
    }

    pub(super) fn execution_transition(
        &self,
        context: &mut Context<'_, '_>,
        kind: ExitKind,
    ) -> io::Result<Option<ExecutionFault>> {
        self.prepare_gate_frame(context.frame_mut());
        // SAFETY: Hosted 只在已安装信号处置的执行线程上处理出口；Frame 窗口与 PTE 表来自
        // 本 State 的地址空间。
        let result = unsafe {
            let frame = context.frame_mut();
            match kind {
                ExitKind::ExecutionEnter => Gate::enter(frame),
                ExitKind::ExecutionReturn => Gate::bridge_return(frame),
                ExitKind::ExecutionSyscallResume => Gate::syscall_resume(frame),
                ExitKind::ExecutionCall => Gate::callback_call(frame),
                ExitKind::ExecutionEnterPacked => Gate::enter_packed(frame),
                _ => Err(io::Error::other(format!(
                    "invalid execution transition {kind:?}"
                ))),
            }
        };
        if let Err(error) = result {
            let Some(access) = Self::access(&error) else {
                return Err(error);
            };
            return match self.resolve_gate_fault(access)? {
                GateRetry::Retry => Ok(None),
                GateRetry::NeedsEviction => {
                    context.drop_permit();
                    self.evict_alias_pool_suspended()?;
                    Ok(None)
                }
                GateRetry::Fault(fault) => Ok(Some(fault)),
            };
        }
        Ok(None)
    }

    /// x64 单字节 `INT3` 桥接调用冷路径：经 `Gate::bridge_call` 解析 `bridge_cache` 并切入
    /// A64 目标，自动恢复 16 KiB 未驻留别名槽/监视页写故障；未命中缓存时推进 `RIP += 1`
    /// 按 `ExecutionExit::Breakpoint` 交付，真实访存故障经 `complete_fault` 交由 Sentry 缺页重试。
    pub(super) fn handle_x64_bridge_call<'a, 'q>(
        &'q self,
        mut context: Context<'a, 'q>,
    ) -> io::Result<Option<Context<'a, 'q>>> {
        let mut retries = 0u32;
        loop {
            self.prepare_gate_frame(context.frame_mut());
            // SAFETY: Hosted 仅在已安装信号处置的执行线程上处理出口；窗口与 PTE 表随 State 存活。
            match unsafe { Gate::bridge_call(context.frame_mut()) } {
                Ok(true) => return Ok(Some(context)),
                Ok(false) => {
                    let frame = context.frame_mut();
                    frame.pc = frame.pc.wrapping_add(1);
                    return self.execution_exit(
                        context,
                        ExecutionEvent {
                            exit: ExecutionExit::Breakpoint,
                            detail: 0,
                        },
                        None,
                    );
                }
                Err(error) => {
                    let Some(access) = Self::access(&error) else {
                        return Err(error);
                    };
                    if retries >= 8 {
                        let fault = self.execution_access_fault(access)?;
                        return self.complete_fault(context, fault);
                    }
                    retries += 1;
                    match self.resolve_gate_fault(access)? {
                        GateRetry::Retry => continue,
                        GateRetry::NeedsEviction => {
                            context.drop_permit();
                            self.evict_alias_pool_suspended()?;
                            // 退还执行许可淘汰后立即交回 `run.rs` 主循环，由 `ensure_permit`
                            // 重新获取许可并检查停止状态后再重入 `INT3` 重试，绝不无许可访存。
                            return Ok(Some(context));
                        }
                        GateRetry::Fault(fault) => return self.complete_fault(context, fault),
                    }
                }
            }
        }
    }

    /// x64 14 字节快进跳板慢路径（16 KiB 未驻留 M2 位图槽、并发淘汰竞态或 DIT）：
    /// 按入口 14 字节精确解析目标并在 `AddressSpace` 核对 `is_native_code`，避免误判为非原生而
    /// 执行序言破坏调用方栈；若目标确实非原生（或已被热补丁），设 `*written` 单步推进首条指令
    /// 越过 16 字节对齐入口，消除重复回退循环。
    pub(super) fn handle_x64_native_trampoline<'a, 'q>(
        &'q self,
        mut context: Context<'a, 'q>,
        written: &mut Option<u64>,
    ) -> io::Result<Option<Context<'a, 'q>>> {
        let entry_pc = context.frame().pc;
        let width = self
            .code
            .lock()
            .expect("hosted code poisoned")
            .target_for(crate::source::Isa::X64)
            .x64_address_width();
        let native_target = {
            let mut space = self.space.lock().expect("hosted address space poisoned");
            let target_pc = space
                .read_code(entry_pc, crate::backend::X64_FAST_FORWARD_LEN)
                .ok()
                .and_then(|bytes| crate::backend::x64_fast_forward_target(entry_pc, &bytes, width));
            if let Some(target_pc) = target_pc {
                if self.page_table_base != 0
                    && let Some(byte_addr) = space.native_code_bitmap_byte(target_pc)?
                {
                    let _ = space.ensure_alias_resident(byte_addr, false, false, false);
                }
                space.is_native_code(target_pc)?.then_some(target_pc)
            } else {
                None
            }
        };
        if let Some(target_pc) = native_target {
            context.frame_mut().pc = target_pc;
            return self.execution_exit(
                context,
                ExecutionEvent {
                    exit: ExecutionExit::NativeTarget,
                    detail: target_pc,
                },
                None,
            );
        }
        *written = Some(entry_pc & !(AddressSpace::PAGE_SIZE - 1));
        Ok(Some(context))
    }

    /// 命中直通白名单且本线程未置 `DISABLE_DIRECT_SYSCALL` 时返回目标 A64 系统调用号。
    pub(super) fn direct_syscall_target(&self, frame: &Frame) -> Option<u16> {
        use asl_abi_shim::{
            EXECUTION_SYSCALL_SLOTS, EXECUTION_VIEW_DISABLE_DIRECT_SYSCALL, ExecutionConfig,
        };
        if frame.isa() != crate::source::Isa::X64
            || frame.execution.state.registers == 0
            || frame.execution.packed != 0
            || frame.execution.state.flags & EXECUTION_VIEW_DISABLE_DIRECT_SYSCALL != 0
        {
            return None;
        }
        let index = usize::try_from(frame.gpr[0]).ok()?;
        if index >= EXECUTION_SYSCALL_SLOTS {
            return None;
        }
        ExecutionConfig::decode_syscall(
            self.syscall_map[index].load(std::sync::atomic::Ordering::Relaxed),
        )
    }

    /// 高频 x64 SYSCALL 直通前的 L1 预写：把当前 x64 状态落盘到公开视图，并将 304 B
    /// `ExecutionCall` 写入 A64 栈 `sp_rec`。监视页写故障与 16 KiB 被淘汰别名槽原地恢复重试；
    /// 真实缺页或栈界异常返回 `Ok(None)`，由调用方无副作用回退到常规 `ExecutionExit::Syscall`。
    pub(super) fn prepare_x64_direct_syscall(
        &self,
        context: &mut Context<'_, '_>,
    ) -> io::Result<Option<(u64, u64)>> {
        let Some(sp_rec) = context
            .frame()
            .execution
            .resume
            .sp
            .checked_sub(crate::state::ExecutionCall::STACK_STRIDE)
        else {
            return Ok(None);
        };
        let sp_rec = sp_rec & !15;
        let mut retries = 0u32;
        loop {
            self.prepare_gate_frame(context.frame_mut());
            // SAFETY: 与 execution_transition 相同。
            match unsafe { Gate::export_view(context.frame()) } {
                Ok(()) => break,
                Err(error) if error.kind() == io::ErrorKind::InvalidInput => return Ok(None),
                Err(error) => {
                    let Some(access) = Self::access(&error) else {
                        return Err(error);
                    };
                    if retries >= 8 {
                        return Ok(None);
                    }
                    retries += 1;
                    match self.resolve_gate_fault(access)? {
                        GateRetry::Retry => continue,
                        GateRetry::NeedsEviction => {
                            context.drop_permit();
                            self.evict_alias_pool_suspended()?;
                        }
                        GateRetry::Fault(_) => return Ok(None),
                    }
                }
            }
        }
        retries = 0;
        loop {
            self.prepare_gate_frame(context.frame_mut());
            // SAFETY: 与 execution_transition 相同。
            match unsafe { Gate::write_stack_call(context.frame(), sp_rec) } {
                Ok(()) => break,
                Err(error) if error.kind() == io::ErrorKind::InvalidInput => return Ok(None),
                Err(error) => {
                    let Some(access) = Self::access(&error) else {
                        return Err(error);
                    };
                    if retries >= 8 {
                        return Ok(None);
                    }
                    retries += 1;
                    match self.resolve_gate_fault(access)? {
                        GateRetry::Retry => continue,
                        GateRetry::NeedsEviction => {
                            context.drop_permit();
                            self.evict_alias_pool_suspended()?;
                        }
                        GateRetry::Fault(_) => return Ok(None),
                    }
                }
            }
        }
        Ok(Some((
            sp_rec,
            context.frame().execution.syscall_resume_address(),
        )))
    }

    /// Context 交回 Sentry 前调用：Sentry 只保留 A64 架构现场。
    /// 监视页写故障与 16 KiB 被淘汰别名槽原地恢复重试；真实未映射/不可写栈页转为 guest `SIGSEGV`，不终止执行线程。
    pub(super) fn execution_park(
        &self,
        context: &mut Context<'_, '_>,
    ) -> io::Result<Option<ExecutionFault>> {
        let mut retries = 0u32;
        loop {
            self.prepare_gate_frame(context.frame_mut());
            // SAFETY: 与 execution_transition 相同。
            let Err(error) = (unsafe { Gate::park(context.frame_mut()) }) else {
                return Ok(None);
            };
            let Some(access) = Self::access(&error) else {
                return Err(error);
            };
            if retries >= 8 {
                return self.execution_access_fault(access).map(Some);
            }
            retries += 1;
            match self.resolve_gate_fault(access)? {
                GateRetry::Retry => continue,
                GateRetry::NeedsEviction => {
                    context.drop_permit();
                    self.evict_alias_pool_suspended()?;
                }
                GateRetry::Fault(fault) => return Ok(Some(fault)),
            }
        }
    }

    pub(super) fn execution_boundary(stop: Stop) -> Option<ExecutionEvent> {
        let (exit, detail) = match stop {
            Stop::Boundary(ExitKind::Syscall) => (ExecutionExit::Syscall, 0),
            Stop::Boundary(ExitKind::X64Interrupt { vector, length }) => (
                ExecutionExit::Interrupt,
                u64::from(vector) | (u64::from(length) << 8),
            ),
            Stop::Boundary(ExitKind::X86SegmentLoad {
                segment,
                selector,
                length,
                pop_bytes,
            }) => (
                ExecutionExit::SegmentLoad,
                asl_abi_shim::encode_segment_load(segment, selector, length, pop_bytes),
            ),
            Stop::Boundary(ExitKind::UnsupportedInstruction) => (ExecutionExit::Unsupported, 0),
            _ => return None,
        };
        Some(ExecutionEvent { exit, detail })
    }

    pub(super) fn execution_exit<'a, 'q>(
        &'q self,
        mut context: Context<'a, 'q>,
        event: ExecutionEvent,
        completion: Option<ExecutionFault>,
    ) -> io::Result<Option<Context<'a, 'q>>> {
        let export = loop {
            match self.export_execution(context.frame_mut(), event)? {
                Ok(fault) => break fault,
                Err(()) => {
                    context.drop_permit();
                    self.evict_alias_pool_suspended()?;
                }
            }
        };
        if let Some(fault) = export {
            let writeback = Writeback {
                frame: Box::new(context.frame().clone()),
                event,
                completion,
                address: fault.address(),
            };
            context
                .frame_mut()
                .resume_execution(event.exit as u64, event.detail);
            return self.defer_writeback(context, writeback, fault);
        }
        self.finish_execution_exit(context, completion)
    }

    pub(super) fn resume_writeback<'a, 'q>(
        &'q self,
        mut context: Context<'a, 'q>,
    ) -> io::Result<Option<Context<'a, 'q>>> {
        let cookie = context.frame().gpr[WRITEBACK_REGISTER];
        if cookie & WRITEBACK_COOKIE_MASK != WRITEBACK_COOKIE_TAG {
            return Ok(Some(context));
        }
        let writeback = self
            .writebacks
            .lock()
            .expect("execution writebacks poisoned")
            .take(context.id(), cookie);
        let Some(mut writeback) = writeback else {
            return Ok(Some(context));
        };
        let export = loop {
            match self.export_execution(&mut writeback.frame, writeback.event)? {
                Ok(fault) => break fault,
                Err(()) => {
                    context.drop_permit();
                    self.evict_alias_pool_suspended()?;
                }
            }
        };
        if let Some(fault) = export {
            // Sentry 已将无法建立映射的故障交付给真实 handler 时，调用方的 RW
            // 视图契约已失效。继续交付同一页会在执行 handler 前重复故障。
            if context.frame().pc != writeback.frame.execution.resume.pc
                && matches!(context.frame().gpr[0] as i32, libc::SIGSEGV | libc::SIGBUS)
                && writeback.address == fault.address()
            {
                return Err(io::Error::other(format!(
                    "execution state is not writable at {:#x}",
                    fault.address()
                )));
            }
            writeback.address = fault.address();
            return self.defer_writeback(context, writeback, fault);
        }
        context.frame_mut().gpr[WRITEBACK_REGISTER] = writeback.frame.gpr[WRITEBACK_REGISTER];
        self.finish_execution_exit(context, writeback.completion)
    }

    #[cold]
    fn defer_writeback<'a, 'q>(
        &'q self,
        mut context: Context<'a, 'q>,
        writeback: Writeback,
        fault: ExecutionFault,
    ) -> io::Result<Option<Context<'a, 'q>>> {
        let cookie = self
            .writebacks
            .lock()
            .expect("execution writebacks poisoned")
            .insert(context.id(), writeback)?;
        context.frame_mut().gpr[WRITEBACK_REGISTER] = cookie;
        context.complete(Stop::Fault(fault), &self.control)?;
        Ok(None)
    }

    fn finish_execution_exit<'a, 'q>(
        &'q self,
        context: Context<'a, 'q>,
        completion: Option<ExecutionFault>,
    ) -> io::Result<Option<Context<'a, 'q>>> {
        if let Some(fault) = completion {
            context.complete(Stop::Fault(fault), &self.control)?;
            Ok(None)
        } else {
            Ok(Some(context))
        }
    }

    /// 返回 `Ok(None)` 表示写回成功，`Ok(Some(fault))` 表示客体访存故障，`Err(())` 表示需要退还许可后淘汰别名槽。
    fn export_execution(
        &self,
        frame: &mut Frame,
        event: ExecutionEvent,
    ) -> io::Result<Result<Option<ExecutionFault>, ()>> {
        let mut retries = 0u32;
        loop {
            self.prepare_gate_frame(frame);
            // SAFETY: Hosted 的执行线程已安装信号处置；窗口与 PTE 表随同一地址空间存活。
            let Err(error) = (unsafe { Gate::leave(frame, event) }) else {
                return Ok(Ok(None));
            };
            let Some(access) = Self::access(&error) else {
                return Err(error);
            };
            if retries >= 8 {
                return self.execution_access_fault(access).map(Some).map(Ok);
            }
            retries += 1;
            match self.resolve_gate_fault(access)? {
                GateRetry::Retry => continue,
                GateRetry::NeedsEviction => return Ok(Err(())),
                GateRetry::Fault(fault) => return Ok(Ok(Some(fault))),
            }
        }
    }

    fn resolve_gate_fault(&self, access: &AccessFault) -> io::Result<GateRetry> {
        if access.write && self.code_write_page(access.address)?.is_some() {
            return Ok(GateRetry::Retry);
        }
        if self.page_table_base != 0 {
            let resolution = {
                let mut space = self.space.lock().expect("hosted address space poisoned");
                let res = space
                    .ensure_alias_resident(access.address, access.write, false, false)
                    .map_err(io::Error::other)?;
                if matches!(res, AliasResolution::Resident(_))
                    && space.backing_eof_bus(access.address)
                {
                    return Ok(GateRetry::Fault(ExecutionFault::software(
                        libc::SIGBUS,
                        libc::BUS_ADRERR,
                        access.address,
                    )));
                }
                res
            };
            match resolution {
                AliasResolution::WatchedWrite(_) => {
                    if self.code_write_page(access.address)?.is_some() {
                        return Ok(GateRetry::Retry);
                    }
                }
                AliasResolution::Resident(_) => return Ok(GateRetry::Retry),
                AliasResolution::NeedsEviction => return Ok(GateRetry::NeedsEviction),
                AliasResolution::Unmapped | AliasResolution::PermissionDenied => {}
            }
        }
        self.execution_access_fault(access).map(GateRetry::Fault)
    }

    fn access(error: &io::Error) -> Option<&AccessFault> {
        error.get_ref()?.downcast_ref()
    }

    fn execution_access_fault(&self, access: &AccessFault) -> io::Result<ExecutionFault> {
        let mapped = self
            .space
            .lock()
            .expect("hosted address space poisoned")
            .mapping(access.address)?
            .is_some();
        let code = if mapped {
            linux_raw_sys::general::SEGV_ACCERR
        } else {
            linux_raw_sys::general::SEGV_MAPERR
        };
        let mut fault = ExecutionFault::software(libc::SIGSEGV, code as i32, access.address);
        fault.syndrome = Some(
            (0x24 << 26)
                | (1 << 25)
                | (u64::from(access.write) << 6)
                | if mapped { 0xf } else { 0x7 },
        );
        Ok(fault)
    }

    /// 返回 Some 表示 shim 已识别的 x64 软件事件，不能再交给 Sentry 变成宿主信号。
    /// None 是实际内存/原生故障，仍由 Sentry 交付给调用方的 A64 信号处理器。
    pub(super) fn execution_fault_event(fault: &ExecutionFault) -> Option<(ExecutionExit, u64)> {
        if fault.native_pc.is_some() || fault.signal() == libc::SIGCHLD {
            return None;
        }
        let exit = match fault.signal() {
            libc::SIGTRAP if fault.code() == libc::SI_KERNEL => ExecutionExit::Breakpoint,
            libc::SIGSEGV
                if fault.code() == libc::SI_KERNEL
                    || fault.syndrome == Some(crate::runtime::execution::X64_SOFTWARE_GP_ESR) =>
            {
                ExecutionExit::GeneralProtection
            }
            libc::SIGFPE if fault.code() == linux_raw_sys::general::FPE_INTDIV as i32 => {
                ExecutionExit::DivideError
            }
            libc::SIGFPE => ExecutionExit::FloatingPoint,
            _ => return None,
        };
        let detail = if exit == ExecutionExit::FloatingPoint {
            fault.code() as u64
        } else {
            0
        };
        Some((exit, detail))
    }
}
