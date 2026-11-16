//! 执行映像入口的 ISA 切换：A64 调用映像的 enter 进入 x64，x64 的 SYSCALL 与 INT3
//! 以事件写回公开状态并返回调用方。生成码的这三类出口经 `shim_gate_leave` 先在
//! 同一原生调用内切换并按跳转表续跑；条件不满足时交回 Rust，Hosted 用同一实现完成。
//! 直接调用缓存命中的 INT3 由 `shim_bridge` 调用 A64 函数，映像的返回点也经它恢复
//! x64；返回段回 Rust 时由 [`Gate::bridge_return`] 完成。
use crate::{
    execution::{
        ExecutionEvent, ExecutionExit, ExecutionFloatingPoint, ExecutionRegisters,
        ExecutionSegments, ExecutionStateView,
    },
    ir::ExitKind,
    runtime::{asm, native::JumpTables},
    source::Isa,
    state::{ExecutionBridgeRecord, Frame},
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
        frame.finish_execution(scalars[0], scalars[1], segments, &floating);
        Ok(())
    }

    /// x64 回到调用方：物化 RFLAGS，写回公开状态，以 event 恢复 A64 现场。
    ///
    /// # Safety
    /// 与 [`Self::enter`] 相同。
    pub(in crate::runtime) unsafe fn leave(
        frame: &mut Frame,
        event: ExecutionEvent,
    ) -> io::Result<()> {
        if frame.isa() != Isa::X64 || frame.execution.state.registers == 0 {
            return Err(io::Error::other("x64 return has no execution call"));
        }
        frame.materialize_flags().map_err(io::Error::other)?;
        if event.exit == ExecutionExit::Syscall {
            frame.gpr[1] = frame.pc;
            frame.gpr[11] = frame.flags;
        }
        let view = frame.execution.state;
        let window = (frame.window_base, frame.window_size);
        let scalars = [frame.flags, frame.pc];
        let segments = frame.execution_segments();
        let floating = frame.execution_floating_point();
        // SAFETY: 调用方保证窗口和信号处置；写入故障保持当前 x64 现场并返回错误。
        unsafe {
            Self::write(window, view.registers, frame.gpr[..16].as_bytes())?;
            Self::write(window, view.registers + 128, scalars.as_bytes())?;
            Self::write(window, view.registers + 144, frame.q.as_bytes())?;
            Self::write(window, view.segments, segments.as_bytes())?;
            Self::write(window, view.floating_point, floating.as_bytes())?;
        }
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
        // SAFETY: 记录位置由 shim_bridge 提交调用时写入，调用方保证窗口与信号处置。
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
            Self::resident(window, frame.sp, bytes.len(), false)?;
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

    /// 由 `shim_gate_leave` 以宿主 ABI 调用：生成码现场已全部存入 Frame，宿主
    /// x18 与 FPCR 已恢复。返回切换后目标产物的入口；0 表示交回 Rust，此时
    /// 若已切换，Frame.exit 为 Fallthrough。A64 Frame 先合并本次 PSTATE，回退
    /// 路径把 Frame.flags 当作原生调用的返回值。
    ///
    /// # Safety
    /// frame 是当前原生调用独占的 Frame，调用发生在其执行线程上。
    pub(super) unsafe extern "C" fn native(frame: *mut Frame, pstate: u64, dit: u64) -> u64 {
        // SAFETY: shim_gate_leave 传入 x28，即本次原生调用的 Frame。
        let frame = unsafe { &mut *frame };
        if frame.isa() == Isa::A64 {
            frame.merge_a64_pstate(pstate, Frame::NZCV_MASK | dit);
        }
        // 暂存的 IC 行须在 Rust 中交付。
        if frame.ic_count != 0 {
            return 0;
        }
        let Ok((kind, _)) = ExitKind::decode(frame.exit) else {
            return 0;
        };
        let event = |exit| ExecutionEvent { exit, detail: 0 };
        // SAFETY: 原生调用期间执行线程已安装信号处置，窗口随调用存活。
        let switched = unsafe {
            match (frame.isa(), kind) {
                (Isa::A64, ExitKind::ExecutionEnter) => Self::enter(frame),
                (Isa::X64, ExitKind::Syscall) => Self::leave(frame, event(ExecutionExit::Syscall)),
                (Isa::X64, ExitKind::X64Breakpoint) => {
                    Self::leave(frame, event(ExecutionExit::Breakpoint))
                }
                _ => return 0,
            }
        };
        if switched.is_err() {
            return 0;
        }
        frame.exit = ExitKind::Fallthrough.encode(0);
        let isa = frame.isa();
        // SAFETY: Frame.tables 是本次调用借用的活跳转表的根。
        unsafe { JumpTables::lookup(frame.tables[Frame::isa_index(isa)], isa, frame.pc) }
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
