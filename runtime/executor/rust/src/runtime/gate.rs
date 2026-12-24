//! 执行映像入口的冷路径 ISA 切换（缺页/`Writebacks`/`DIT`/罕见延迟标志/直通 syscall
//! 预写与恢复）。热路径全部由 `interwork.S` 在同一原生调用内完成，不经 Rust。
use crate::{
    runtime::asm,
    source::Isa,
    state::{ExecutionBridgeRecord, ExecutionCall, Frame},
};
use asl_abi_shim::{
    ExecutionEvent, ExecutionExit, ExecutionFloatingPoint, ExecutionRegisters, ExecutionSegments,
    ExecutionStateView,
};
use std::io;
use zerocopy::{FromBytes, FromZeros, IntoBytes};

pub(crate) struct Gate;

/// 执行状态复制访问故障，带缺页处理所需的精确 guest 地址。
#[derive(Debug, thiserror::Error)]
#[error("execution state access fault at {address:#x}, write={write}")]
pub(in crate::runtime) struct AccessFault {
    pub address: u64,
    pub write: bool,
}

impl Gate {
    /// A64 调用 enter：x0 是 `ExecutionStateView` 的 guest 地址，LR 是返回点。
    ///
    /// # Safety
    /// 当前线程已安装 runtime 信号处置并放行同步 SIGSEGV/SIGBUS；
    /// Frame 的窗口字段描述仍然存活的 guest 窗口。
    pub(in crate::runtime) unsafe fn enter(frame: &mut Frame) -> io::Result<()> {
        // 嵌套调用（A64 回调 x64）会覆盖 Frame 中外层 bridge 调用的现场。
        // SAFETY: 调用方保证信号处置与窗口。
        unsafe { Self::park(frame) }?;
        let argument = frame.gpr[0];
        let window = (frame.window_base, frame.window_size);
        let mut view = ExecutionStateView::new_zeroed();
        let mut scalars = [0_u64; 2];
        let mut segments = ExecutionSegments::new_zeroed();
        let mut floating = ExecutionFloatingPoint::new_zeroed();
        // SAFETY: 同上；小段状态先读，失败时 A64 现场仍可重试。
        unsafe {
            Self::read(window, argument, view.as_mut_bytes())?;
        }
        let isa = Self::validate_enter_view(view.flags, frame.allowed_isa)?;
        // SAFETY: 同上；非零门铃在修改 A64 Frame 前以 Acquire 读取。
        if unsafe { Self::check_doorbell(window, view.doorbell)? } {
            frame.pc = frame.gpr[30];
            frame.gpr[0] = ExecutionExit::Retry as u64;
            frame.gpr[1] = 0;
            return Ok(());
        }
        // SAFETY: 同上；小段状态先读，失败时 A64 现场仍可重试。
        unsafe {
            Self::read(window, view.segments, segments.as_mut_bytes())?;
            Self::read(window, view.floating_point, floating.as_mut_bytes())?;
        }
        frame.begin_execution(view);
        // SAFETY: 窗口和信号处置仍有效。两次大段读直接填入当前帧。
        let loaded = unsafe {
            Self::read(window, view.registers, frame.gpr[..16].as_mut_bytes())
                .and_then(|()| Self::read(window, view.registers + 128, scalars.as_mut_bytes()))
                .and_then(|()| Self::read(window, view.registers + 144, frame.q.as_mut_bytes()))
        };
        if let Err(error) = loaded {
            frame.abort_execution_enter(argument);
            return Err(error);
        }
        frame.finish_execution(isa, scalars[0], scalars[1], segments, &floating);
        Ok(())
    }

    fn validate_enter_view(flags: u64, allowed_isa: u32) -> io::Result<Isa> {
        if flags & !asl_abi_shim::EXECUTION_VIEW_FLAGS_MASK != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid execution view flags: {flags:#x}"),
            ));
        }
        let (isa, required) = if flags & asl_abi_shim::EXECUTION_VIEW_MODE_X86 != 0 {
            (Isa::X86, asl_abi_shim::EXECUTION_ISA_X86)
        } else {
            (Isa::X64, asl_abi_shim::EXECUTION_ISA_X64)
        };
        if allowed_isa & required == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("execution mode {isa:?} not enabled by config isa={allowed_isa:#x}"),
            ));
        }
        Ok(isa)
    }

    fn validate_x64_only_view(flags: u64, allowed_isa: u32, operation: &str) -> io::Result<()> {
        let isa = Self::validate_enter_view(flags, allowed_isa)?;
        if isa != Isa::X64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{operation} requires Isa::X64, got {isa:?}"),
            ));
        }
        Ok(())
    }

    /// A64 调用反向回调 `EXECUTION_CALL(target_pc=x0, view=x1)` 的冷路径：
    /// 先停放外层 bridge、校验并读取状态、向 x64 栈压入哨兵返回地址后再提交切换。
    ///
    /// # Safety
    /// 与 [`Self::enter`] 相同。
    pub(in crate::runtime) unsafe fn callback_call(frame: &mut Frame) -> io::Result<()> {
        // SAFETY: 调用方保证信号处置与窗口。
        unsafe { Self::park(frame) }?;
        let target_pc = frame.gpr[0];
        let view_arg = frame.gpr[1];
        let window = (frame.window_base, frame.window_size);
        let mut view = ExecutionStateView::new_zeroed();
        let mut registers = ExecutionRegisters::new_zeroed();
        let mut segments = ExecutionSegments::new_zeroed();
        let mut floating = ExecutionFloatingPoint::new_zeroed();
        // SAFETY: 全部读取与压栈均在修改 A64 Frame 之前完成，任意故障可无副作用重试。
        unsafe {
            Self::read(window, view_arg, view.as_mut_bytes())?;
        }
        Self::validate_x64_only_view(view.flags, frame.allowed_isa, "EXECUTION_CALL")?;
        // SAFETY: 同上；门铃触发时未修改 x64 栈与 A64 现场。
        if unsafe { Self::check_doorbell(window, view.doorbell)? } {
            frame.pc = frame.gpr[30];
            frame.gpr[0] = ExecutionExit::Retry as u64;
            frame.gpr[1] = 0;
            return Ok(());
        }
        // SAFETY: 同上。
        unsafe {
            Self::read(window, view.registers, registers.as_mut_bytes())?;
            Self::read(window, view.segments, segments.as_mut_bytes())?;
            Self::read(window, view.floating_point, floating.as_mut_bytes())?;
        }
        let new_rsp = registers.gpr[4].wrapping_sub(8);
        let return_address = frame.execution_binding[0]
            .wrapping_sub(asl_abi_shim::EXECUTION_RETURN as u64)
            .wrapping_add(asl_abi_shim::EXECUTION_CALLBACK_RETURN as u64);
        // SAFETY: 压入哨兵返回地址；故障发生在提交前，A64 现场保持不变。
        unsafe {
            Self::write(window, new_rsp, return_address.as_bytes())?;
        }
        frame.begin_execution(view);
        frame.gpr[..16].copy_from_slice(&registers.gpr);
        frame.gpr[4] = new_rsp;
        frame.q = registers.vectors;
        frame.finish_execution(Isa::X64, registers.flags, target_pc, segments, &floating);
        Ok(())
    }

    /// A64 调用 `EXECUTION_ENTER_PACKED` 的冷路径：
    /// `x0..x15` = x64 GPR、`q0..q15` = XMM0..15、`x20` = target_pc、`x21` = rflags、`x22` = view_addr。
    ///
    /// # Safety
    /// 与 [`Self::enter`] 相同。
    pub(in crate::runtime) unsafe fn enter_packed(frame: &mut Frame) -> io::Result<()> {
        // SAFETY: 调用方保证信号处置与窗口。
        unsafe { Self::park(frame) }?;
        let target_pc = frame.gpr[20];
        let rflags = frame.gpr[21];
        let view_addr = frame.gpr[22];
        let window = (frame.window_base, frame.window_size);
        let mut view = ExecutionStateView::new_zeroed();
        let mut segments = ExecutionSegments::new_zeroed();
        let mut floating = ExecutionFloatingPoint::new_zeroed();
        let mut ymm_hi = [[0u8; 16]; 16];
        // SAFETY: 全部读取在修改 A64 Frame 之前完成，任意故障无副作用重试。
        unsafe {
            Self::read(window, view_addr, view.as_mut_bytes())?;
        }
        Self::validate_x64_only_view(view.flags, frame.allowed_isa, "EXECUTION_ENTER_PACKED")?;
        Self::host(window, view.registers, size_of::<ExecutionRegisters>())?;
        // SAFETY: 同上；门铃触发前把实时寄存器落盘至 view.registers，满足冷退全局不变量。
        if unsafe { Self::check_doorbell(window, view.doorbell)? } {
            let scalars = [rflags, target_pc];
            // SAFETY: 窗口与信号处置有效；写入故障保留 A64 现场供重试。
            unsafe {
                Self::write(window, view.registers, frame.gpr[..16].as_bytes())?;
                Self::write(window, view.registers + 128, scalars.as_bytes())?;
                Self::write(window, view.registers + 144, frame.q[..16].as_bytes())?;
            }
            frame.pc = frame.gpr[30];
            frame.gpr[19] = ExecutionExit::Retry as u64;
            frame.gpr[20] = 0;
            frame.gpr[21] = rflags;
            frame.gpr[22] = view_addr;
            return Ok(());
        }
        // SAFETY: 同上。
        unsafe {
            Self::read(window, view.segments, segments.as_mut_bytes())?;
            Self::read(window, view.floating_point, floating.as_mut_bytes())?;
            Self::read(window, view.registers + 400, ymm_hi.as_mut_bytes())?;
        }
        frame.begin_execution_packed(view, view_addr);
        frame.q[16..32].copy_from_slice(&ymm_hi);
        frame.finish_execution(Isa::X64, rflags, target_pc, segments, &floating);
        Ok(())
    }

    /// 仅将当前 x86/x64 Frame 写回公开 `ExecutionStateView`，保持 `Frame.isa` 不变。
    /// 供高频 x64 SYSCALL 直通提交前的 L1 预写与 `Gate::leave` 复用。
    ///
    /// # Safety
    /// 与 [`Self::enter`] 相同。
    pub(in crate::runtime) unsafe fn export_view(frame: &Frame) -> io::Result<()> {
        if !frame.isa().is_x86_family() || frame.execution.state.registers == 0 {
            return Err(io::Error::other("x86/x64 export has no execution call"));
        }
        let view = frame.execution.state;
        let window = (frame.window_base, frame.window_size);
        let scalars = [frame.flags, frame.pc];
        let segments = frame.execution_segments();
        let floating = frame.execution_floating_point();
        // SAFETY: `frame.x64_features` 为 0 或指向地址空间存活的只读 `AtomicU32`。
        let features = unsafe { Self::x64_features(frame) };
        let zero_ymm = view.flags & asl_abi_shim::EXECUTION_VIEW_ZERO_YMM != 0
            && (features & u32::from(Frame::X64_FEATURE_YMM)) == 0;
        // SAFETY: 调用方保证窗口和信号处置；写入故障保持当前 x64 现场并返回错误。
        unsafe {
            Self::write(window, view.registers, frame.gpr[..16].as_bytes())?;
            Self::write(window, view.registers + 128, scalars.as_bytes())?;
            if zero_ymm {
                static ZERO_YMM: [[u8; 16]; 16] = [[0; 16]; 16];
                Self::write(window, view.registers + 144, frame.q[..16].as_bytes())?;
                Self::write(window, view.registers + 400, ZERO_YMM.as_bytes())?;
            } else {
                Self::write(window, view.registers + 144, frame.q.as_bytes())?;
            }
            Self::write(window, view.segments, segments.as_bytes())?;
            Self::write(window, view.floating_point, floating.as_bytes())?;
        }
        Ok(())
    }

    /// # Safety
    /// `frame.x64_features` 为 0 或指向当前地址空间存活的 `AtomicU32`。
    unsafe fn x64_features(frame: &Frame) -> u32 {
        if frame.x64_features == 0 {
            u32::from(Frame::X64_FEATURE_YMM | Frame::X64_FEATURE_X87)
        } else {
            // SAFETY: 见函数前提。
            unsafe {
                (*(frame.x64_features as *const std::sync::atomic::AtomicU32))
                    .load(std::sync::atomic::Ordering::Acquire)
            }
        }
    }

    /// 将当前 `Frame.execution`（304 B）写入 A64 栈 `sp_rec`，供直通 syscall 阻塞迁移、
    /// 异步信号返回或 Checkpoint 恢复后无损重建。
    ///
    /// # Safety
    /// 与 [`Self::enter`] 相同。
    pub(in crate::runtime) unsafe fn write_stack_call(
        frame: &Frame,
        sp_rec: u64,
    ) -> io::Result<()> {
        let window = (frame.window_base, frame.window_size);
        // SAFETY: 调用方保证窗口与信号处置；写入故障返回 AccessFault 供回退常规路径。
        unsafe { Self::write(window, sp_rec, frame.execution.as_bytes()) }
    }

    /// `EXECUTION_SYSCALL_RESUME`：从 A64 栈 `frame.sp` 读回 `ExecutionCall`，从公开状态
    /// 视图重载 x64 现场并将 A64 返回值 `x0` 写入 `RAX`，无缝切回 x64 续跑。
    ///
    /// # Safety
    /// 与 [`Self::enter`] 相同。
    pub(in crate::runtime) unsafe fn syscall_resume(frame: &mut Frame) -> io::Result<()> {
        if frame.isa() != Isa::A64 {
            return Err(io::Error::other("syscall resume requires an A64 frame"));
        }
        let window = (frame.window_base, frame.window_size);
        let mut call_bytes = [0u8; ExecutionCall::SIZE];
        let mut registers = ExecutionRegisters::new_zeroed();
        let mut segments = ExecutionSegments::new_zeroed();
        let mut floating = ExecutionFloatingPoint::new_zeroed();
        // SAFETY: 全部读取在修改 Frame 之前完成，Checkpoint 恢复缺页时可幂等重试。
        unsafe {
            Self::read(window, frame.sp, &mut call_bytes)?;
        }
        let call = ExecutionCall::read_from_bytes(&call_bytes).expect("execution call size");
        if call.state.registers == 0 {
            return Err(io::Error::other(
                "syscall resume stack record has empty execution view",
            ));
        }
        Self::validate_x64_only_view(
            call.state.flags,
            frame.allowed_isa,
            "EXECUTION_SYSCALL_RESUME",
        )?;
        // SAFETY: 同上；先检查门铃，故障保留 A64 现场供幂等重试。
        let doorbell_set = unsafe { Self::check_doorbell(window, call.state.doorbell)? };
        let ret_val = frame.gpr[0];
        if doorbell_set {
            let is_packed = call.packed != 0;
            if is_packed {
                // SAFETY: 门铃触发且 packed 约定要求向调用方直返实时 GPR/XMM/RFLAGS。
                unsafe {
                    Self::read(window, call.state.registers, registers.as_mut_bytes())?;
                }
            }
            // 直通 syscall 已完成，将更新后的 RAX 写回公开视图后以 Retry 交回调用方。
            // SAFETY: 同上；写故障不改写 Frame，支持幂等重试。
            unsafe { Self::write(window, call.state.registers, ret_val.as_bytes())? };
            frame.execution = call;
            if is_packed {
                frame.gpr[..16].copy_from_slice(&registers.gpr);
                frame.gpr[0] = ret_val;
                frame.q = registers.vectors;
                frame.flags = registers.flags;
            }
            frame.resume_execution(ExecutionExit::Retry as u64, 0);
            return Ok(());
        }
        // SAFETY: 同上。
        unsafe {
            Self::read(window, call.state.registers, registers.as_mut_bytes())?;
            Self::read(window, call.state.segments, segments.as_mut_bytes())?;
            Self::read(window, call.state.floating_point, floating.as_mut_bytes())?;
        }
        frame.execution = call;
        frame.gpr[..16].copy_from_slice(&registers.gpr);
        frame.gpr[0] = ret_val;
        frame.q = registers.vectors;
        frame.finish_execution(Isa::X64, registers.flags, registers.pc, segments, &floating);
        Ok(())
    }

    /// 校验并按单拷贝 Acquire 原子语义读取可选的 4 字节对齐协作门铃；非零返回 `Ok(true)`。
    ///
    /// # Safety
    /// 与 [`Self::enter`] 相同。
    unsafe fn check_doorbell(window: (u64, u64), doorbell: u64) -> io::Result<bool> {
        if doorbell == 0 {
            return Ok(false);
        }
        if !doorbell.is_multiple_of(4) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("misaligned execution doorbell: {doorbell:#x}"),
            ));
        }
        let address = Self::host(window, doorbell, size_of::<u32>())?;
        // SAFETY: `address` 4 字节对齐且位于 guest 窗口内，由信号修正处理同步缺页。
        let word = unsafe { asm::source_load_u32_acquire(address) }.map_err(|fault| {
            Self::access_fault(window.0, address, size_of::<u32>(), fault, false)
        })?;
        Ok(word != 0)
    }

    /// x86/x64 回到调用方：物化 RFLAGS/EFLAGS，写回公开状态，以 event 恢复 A64 现场。
    ///
    /// # Safety
    /// 与 [`Self::enter`] 相同。
    pub(in crate::runtime) unsafe fn leave(
        frame: &mut Frame,
        event: ExecutionEvent,
    ) -> io::Result<()> {
        if !frame.isa().is_x86_family() || frame.execution.state.registers == 0 {
            return Err(io::Error::other("x86/x64 return has no execution call"));
        }
        frame.materialize_flags().map_err(io::Error::other)?;
        if frame.isa() == Isa::X64 && event.exit == ExecutionExit::Syscall {
            frame.gpr[1] = frame.pc;
            frame.gpr[11] = frame.flags;
        }
        // SAFETY: 调用方保证窗口和信号处置；写入故障保持当前 x64 现场并返回错误。
        unsafe { Self::export_view(frame) }?;
        frame.resume_execution(event.exit as u64, event.detail);
        Ok(())
    }

    /// Frame 中 bridge 调用的外层现场即将丢失（嵌套 enter、Context 交回 Sentry）时
    /// 存入其栈记录。
    ///
    /// # Safety
    /// 与 [`Self::enter`] 相同。
    pub(in crate::runtime) unsafe fn park(frame: &mut Frame) -> io::Result<()> {
        if frame.isa() != Isa::A64 || frame.execution.state.registers == 0 {
            return Ok(());
        }
        let record = frame.execution.stack_record;
        let floating = frame.execution_floating_point();
        // SAFETY: 记录位置由 interwork_bridge 提交调用时写入，调用方保证窗口与信号处置。
        let window = (frame.window_base, frame.window_size);
        unsafe {
            Self::write(
                window,
                record + core::mem::offset_of!(ExecutionBridgeRecord, call) as u64,
                frame.execution.as_bytes(),
            )?;
            Self::write(
                window,
                record + core::mem::offset_of!(ExecutionBridgeRecord, floating) as u64,
                floating.as_bytes(),
            )?;
        }
        frame.execution.state.registers = 0;
        Ok(())
    }

    /// 映像返回点：A64 SP 指向 bridge 调用时保存的记录。
    ///
    /// # Safety
    /// 与 [`Self::enter`] 相同。
    pub(in crate::runtime) unsafe fn bridge_return(frame: &mut Frame) -> io::Result<()> {
        if frame.isa() != Isa::A64 {
            return Err(io::Error::other("bridge return requires an A64 frame"));
        }
        let mut bytes = [0; ExecutionBridgeRecord::SIZE];
        let window = (frame.window_base, frame.window_size);
        // SAFETY: 调用方保证信号处置与窗口。
        unsafe {
            Self::read(window, frame.sp, &mut bytes)?;
        }
        let record = ExecutionBridgeRecord::read_from_bytes(&bytes).expect("record size");
        if frame.execution.state.registers == 0 {
            let view = record.call.state;
            // 恢复后的映射按缺页建立；x64 运行后必须能写回公开状态才能交回 Sentry。
            // 在 A64 现场尚未改变时触及各页，失败保留返回点供 Sentry 重试。
            // SAFETY: 同上；这些区域由执行调用方独占，写回原字节不改变公开状态。
            unsafe {
                Self::resident(
                    window,
                    view.registers,
                    size_of::<ExecutionRegisters>(),
                    true,
                )?;
                Self::resident(window, view.segments, size_of::<ExecutionSegments>(), true)?;
                Self::resident(
                    window,
                    view.floating_point,
                    size_of::<ExecutionFloatingPoint>(),
                    true,
                )?;
            }
        }
        frame.finish_execution_bridge(&record);
        Ok(())
    }

    unsafe fn resident(
        window: (u64, u64),
        pointer: u64,
        length: usize,
        write: bool,
    ) -> io::Result<()> {
        let host = Self::host(window, pointer, length)?;
        let page = crate::runtime::memory::AddressSpace::PAGE_SIZE;
        let mut address = pointer;
        while address < pointer + length as u64 {
            let mut byte = [0];
            let actual = host + (address - pointer);
            // SAFETY: 范围位于窗口内；叶函数的信号修正处理尚未建立的映射。
            let probe = unsafe {
                asm::source_copy(&mut byte, actual).and_then(|()| {
                    if write {
                        asm::guest_write(actual, &byte)
                    } else {
                        Ok(())
                    }
                })
            };
            // 读探针也可能遇到完全未映射的页，建立映射时仍需满足调用方的写权限。
            probe.map_err(|fault| Self::access_fault(window.0, actual, 1, fault, write))?;
            address = (address & !(page - 1)) + page;
        }
        Ok(())
    }

    fn host(window: (u64, u64), pointer: u64, length: usize) -> io::Result<u64> {
        let (base, size) = window;
        match pointer.checked_add(length as u64) {
            Some(end) if pointer != 0 && end <= size => Ok(base + pointer),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "execution state {pointer:#x}+{length:#x} outside guest window size={size:#x}"
                ),
            )),
        }
    }

    unsafe fn read(window: (u64, u64), pointer: u64, bytes: &mut [u8]) -> io::Result<()> {
        let address = Self::host(window, pointer, bytes.len())?;
        // SAFETY: 地址在窗口内；信号修正返回同步复制故障的地址。
        unsafe { asm::source_copy(bytes, address) }
            .map_err(|fault| Self::access_fault(window.0, address, bytes.len(), fault, false))
    }

    unsafe fn write(window: (u64, u64), pointer: u64, bytes: &[u8]) -> io::Result<()> {
        let address = Self::host(window, pointer, bytes.len())?;
        // SAFETY: 地址在窗口内；信号修正返回同步复制故障的地址。
        unsafe { asm::guest_write(address, bytes) }
            .map_err(|fault| Self::access_fault(window.0, address, bytes.len(), fault, true))
    }

    #[cold]
    fn access_fault(base: u64, start: u64, length: usize, fault: u64, write: bool) -> io::Error {
        if (start..start + length as u64).contains(&fault) {
            io::Error::new(
                io::ErrorKind::InvalidData,
                AccessFault {
                    address: fault - base,
                    write,
                },
            )
        } else {
            io::Error::other(format!(
                "execution copy fault outside guest range {start:#x}+{length:#x}: {fault:#x}"
            ))
        }
    }
}
