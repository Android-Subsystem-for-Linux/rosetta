//! xta64 的 ISA 切换：A64 `HLT #0x724` 进入 x64，x64 的 syscall 与 INT3 以事件
//! 回到 A64 gate。生成码的这三类出口经 `shim_gate_leave` 先在同一原生调用内
//! 切换并按跳转表续跑；条件不满足时交回 Rust，Hosted 用同一实现完成切换。
//! 已登记 wrapper 的 bridge 由 `shim_bridge` 直接调用 A64 函数，返回点 `HLT #0x725`
//! 也经它恢复 x64；返回段回 Rust 时由 [`Gate::bridge_return`] 完成。
use crate::{
    ir::ExitKind,
    runtime::{asm, native::JumpTables},
    source::Isa,
    state::Frame,
    xta64::{X64BridgeRecord, X64EMU_STATE_SIZE, Xta64Event, Xta64Exit, Xta64Options},
};
use std::io;

pub(crate) struct Gate;

impl Gate {
    /// A64 gate 进入 x64：x0 是 guest `x64emu_t*`。
    ///
    /// # Safety
    /// 当前线程已安装 runtime 信号处置并放行同步 SIGSEGV/SIGBUS；
    /// Frame 的窗口字段描述仍然存活的 guest 窗口。
    pub(in crate::runtime) unsafe fn enter(frame: &mut Frame) -> io::Result<()> {
        if frame.isa() != Isa::A64 {
            return Err(io::Error::other("xta64 enter requires an A64 frame"));
        }
        // A64 回调 x64 时新会话会覆盖 Frame 中外层 bridge 调用的会话。
        // SAFETY: 调用方保证信号处置与窗口。
        unsafe { Self::park(frame) }?;
        let pointer = frame.gpr[0];
        let bridges = frame.gpr[1];
        let options = Xta64Options::from_register(frame.gpr[2]).map_err(io::Error::other)?;
        let mut bytes = [0; X64EMU_STATE_SIZE];
        // SAFETY: 调用方保证信号处置与窗口。
        unsafe { Self::read(frame, pointer, &mut bytes) }?;
        frame.enter_x64emu(&bytes, pointer);
        frame.xta64_bridges = bridges;
        frame.xta64_options = options.to_register();
        Ok(())
    }

    /// 最近一次进入 gate 时记下的 Box64 选项；会话离开 Frame 时随记录保存。
    pub(in crate::runtime) fn options(frame: &Frame) -> Xta64Options {
        Xta64Options {
            fast_nan: frame.xta64_options as u8,
            fast_round: (frame.xta64_options >> 8) as u8,
        }
    }

    /// Frame 中 bridge 调用的 x64 会话即将丢失（嵌套 gate 进入、Context 交回 Sentry）
    /// 时存入其记录。
    ///
    /// # Safety
    /// 与 [`Self::enter`] 相同。
    pub(in crate::runtime) unsafe fn park(frame: &mut Frame) -> io::Result<()> {
        use zerocopy::IntoBytes;
        if frame.isa() != Isa::A64 || frame.xta64 == 0 {
            return Ok(());
        }
        // 与 shim_bridge_call 相同的记录位置。
        let record = (frame.xta64_resume.sp - X64BridgeRecord::SIZE as u64) & !15;
        let session = Frame::X64_SESSION as usize..Frame::X64_SESSION_END as usize;
        let bytes = frame.as_bytes()[session.clone()].to_vec();
        // SAFETY: 调用方保证信号处置与窗口。
        unsafe { Self::write(frame, record + X64BridgeRecord::SESSION as u64, &bytes) }?;
        // A64 的空会话全为 0；bridge 登记与选项属于进程，留在 Frame。
        let (bridges, options) = (frame.xta64_bridges, frame.xta64_options);
        frame.as_mut_bytes()[session].fill(0);
        frame.xta64_bridges = bridges;
        frame.xta64_options = options;
        Ok(())
    }

    /// bridge 直接调用的 A64 返回点：A64 SP 指向调用时保存的记录。
    ///
    /// # Safety
    /// 与 [`Self::enter`] 相同。
    pub(in crate::runtime) unsafe fn bridge_return(frame: &mut Frame) -> io::Result<()> {
        use zerocopy::FromBytes;
        if frame.isa() != Isa::A64 {
            return Err(io::Error::other("x64 bridge return requires an A64 frame"));
        }
        let mut bytes = [0; X64BridgeRecord::SIZE];
        // SAFETY: 调用方保证信号处置与窗口。
        unsafe { Self::read(frame, frame.sp, &mut bytes) }?;
        let record = X64BridgeRecord::read_from_bytes(&bytes).expect("record size");
        frame.finish_x64_bridge(&record);
        Ok(())
    }

    /// x64 回到 A64 gate：物化 RFLAGS，写回 `x64emu_t`，以 event 恢复 gate 现场。
    ///
    /// # Safety
    /// 与 [`Self::enter`] 相同。
    pub(in crate::runtime) unsafe fn leave(frame: &mut Frame, event: Xta64Event) -> io::Result<()> {
        if frame.isa() != Isa::X64 || frame.xta64 == 0 {
            return Err(io::Error::other("x64 gate return has no x64emu_t"));
        }
        frame.materialize_flags().map_err(io::Error::other)?;
        let pointer = frame.xta64;
        let mut bytes = [0; X64EMU_STATE_SIZE];
        // SAFETY: 调用方保证信号处置与窗口。
        unsafe { Self::read(frame, pointer, &mut bytes) }?;
        frame.export_x64emu(&mut bytes);
        // SAFETY: 同上。
        unsafe { Self::write(frame, pointer, &bytes) }?;
        frame.resume_xta64(event);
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
        let event = |exit| Xta64Event { exit, detail: 0 };
        // SAFETY: 原生调用期间执行线程已安装信号处置，窗口随调用存活。
        let switched = unsafe {
            match (frame.isa(), kind) {
                (Isa::A64, ExitKind::Xta64Enter) => Self::enter(frame),
                (Isa::X64, ExitKind::Syscall) => Self::leave(frame, event(Xta64Exit::Syscall)),
                (Isa::X64, ExitKind::X64Breakpoint) => {
                    Self::leave(frame, event(Xta64Exit::Breakpoint))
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

    fn host(frame: &Frame, pointer: u64, length: usize) -> io::Result<u64> {
        match pointer.checked_add(length as u64) {
            Some(end) if pointer != 0 && end <= frame.window_size => {
                Ok(frame.window_base + pointer)
            }
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "x64emu_t {pointer:#x}+{length:#x} outside guest window size={:#x}",
                    frame.window_size
                ),
            )),
        }
    }

    unsafe fn read(frame: &Frame, pointer: u64, bytes: &mut [u8]) -> io::Result<()> {
        let address = Self::host(frame, pointer, bytes.len())?;
        // SAFETY: 地址在窗口内；不可读的页由源码读取叶的信号修正返回失败。
        if unsafe { asm::source_copy(bytes, address) } {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "x64emu_t read fault at {pointer:#x} size={:#x}",
                    bytes.len()
                ),
            ))
        }
    }

    unsafe fn write(frame: &Frame, pointer: u64, bytes: &[u8]) -> io::Result<()> {
        let address = Self::host(frame, pointer, bytes.len())?;
        // SAFETY: 地址在窗口内；不可写的页由 guest 写叶的信号修正返回失败。
        if unsafe { asm::guest_write(address, bytes) } {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "x64emu_t write fault at {pointer:#x} size={:#x}",
                    bytes.len()
                ),
            ))
        }
    }
}
