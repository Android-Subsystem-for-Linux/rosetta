//! 单线程原生执行边界：活动登记、现场与冷退出由同一个执行者负责。
use super::{
    Executable, Fault, JumpTables, Wake,
    scratch::{ScratchExecutable, SingleStepScratch},
    signal::{self, ActiveOwner, NativeOutcome},
};
use crate::{backend::Artifact, ir::ExitKind, state::Frame};
use std::{
    io,
    ops::Range,
    os::fd::OwnedFd,
    sync::{Arc, atomic::Ordering},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    Boundary(ExitKind),
    Fault(Fault),
    /// 原生控制通知；调用者确认当前共享 Interrupt/停止条件后决定动作。
    Interrupted,
    /// x64/x86 强序访存（`LDAPR`/`LDAPUR`/`STLR`/`STLUR`/LRCPC3 SIMD）触发 `SIGBUS/BUS_ADRALN`：
    /// 现场已精确恢复至故障 guest PC，调用方可将该 PC 加入 `tso_unaligned` 并重编为 Half-Barrier 重试。
    TsoUnaligned,
}

pub(super) const X64_SOFTWARE_GP_ESR: u64 = (0x24 << 26) | (1 << 25) | 0xf;

pub struct ExecutionThread {
    registration: signal::Registration,
    scratch: Option<SingleStepScratch>,
    seen_mapping: usize,
    seen_code_epoch: u64,
}

enum ExecutionTarget<'a> {
    Arena {
        executable: &'a Executable,
        tables: Option<&'a JumpTables>,
    },
    Single(&'a ScratchExecutable),
}

impl ExecutionThread {
    /// 在实际执行线程中接管并绑定 Sentry 的非阻塞控制 pipe。
    /// 成功后该线程将SIGCHLD专用于控制，注销时恢复原mask这一位。
    pub fn bind_interrupt(&mut self, fd: OwnedFd) -> io::Result<()> {
        self.registration.bind_interrupt(fd)
    }

    pub(in crate::runtime) fn clear_recovery_cache(&mut self) {
        self.registration.clear_recovery_cache();
    }

    /// 先确认旧通知，再读取当前 Context 的共享 Interrupt。不能反序。
    pub fn acknowledge_interrupt(&mut self) -> io::Result<bool> {
        self.registration.acknowledge_interrupt()
    }
    pub fn new() -> io::Result<Self> {
        #[cfg(target_os = "android")]
        android_logger::init_once(
            android_logger::Config::default()
                .with_tag("shim")
                .with_max_level(log::LevelFilter::Info),
        );
        Ok(Self {
            registration: signal::Registration::new()?,
            scratch: None,
            seen_mapping: 0,
            seen_code_epoch: 0,
        })
    }

    /// 在专用原生线程内创建执行端及其内部唤醒端，后者交给控制者持有。
    /// 当前线程的 SIGCHLD 必须在出生时已屏蔽，否则 EINVAL。附着期间
    /// 启用它；Drop 在注销前重新屏蔽且不再打开，调用者随后退出本线程。
    /// 此时尚不需要 Msg/Queue，可等 Sentry 初始化以后再 bind/Start。
    pub fn new_with_wake() -> io::Result<(Self, Wake)> {
        let mut execution = Self::new()?;
        let wake = execution.registration.create_wake()?;
        Ok((execution, wake))
    }

    /// 执行已编译代码，冷边界完整保存当前支持的架构现场。
    ///
    /// # Safety
    /// window_base 必须按 32 字节对齐，指向调用方独占并保持存活的 guest 地址窗口。所有
    /// guest 地址只能访问该窗口或产生宿主故障，不能指向宿主对象；代码不并发修改。
    /// 含 cache 指令时，平移须保留 CTR_EL0 的缓存行及 DCZID_EL0 的清零块对齐。
    /// 程序须能终止，或已绑定控制 pipe 且有外部通知来源。受控执行线程须屏蔽本模块
    /// 未托管的异步信号，避免通知藏在不受控宿主 handler 内后直接返回 guest。
    /// 同步故障返回Fault，原生控制及排他协调的暂停返回Interrupted；调用方按恢复PC续跑。
    /// 未绑定控制源的有限片段可执行，但排他操作须等待它自然返回。
    /// x64 当前保留 RFLAGS.TF/AC 的值，但尚未实现单步与 alignment-check 事件；
    /// 调用方不能依赖这些事件。本入口不提供 CET、MPX 或 Linux x64 Hosted ABI。
    /// x64 跨页写要求调用期间映射、权限和后备文件长度稳定；数据可以并发改变，
    /// 但外部并发截短文件造成的精确写故障尚不支持。
    pub unsafe fn run(
        &mut self,
        executable: &Executable,
        frame: &mut Frame,
        window_base: u64,
    ) -> io::Result<Stop> {
        // SAFETY: 沿用调用方保证的 `run` 前提；独立入口强制同步 ISB。
        let outcome =
            unsafe { self.execute_hosted(executable, frame, window_base, None, None, true) }?;
        outcome
            .into_stop()
            .ok_or_else(|| io::Error::other("unexpected soft-mmu outcome on direct run"))
    }

    pub(super) unsafe fn execute(
        &mut self,
        executable: &Executable,
        frame: &mut Frame,
        window_base: u64,
        tables: Option<&JumpTables>,
    ) -> io::Result<Stop> {
        // SAFETY: 沿用调用方保证的 `execute` 前提；按 `Mapping::code_epoch` 按需同步 ISB。
        let outcome =
            unsafe { self.execute_hosted(executable, frame, window_base, tables, None, false) }?;
        outcome
            .into_stop()
            .ok_or_else(|| io::Error::other("unexpected soft-mmu outcome on direct execute"))
    }

    /// Hosted 内部入口：完整返回 `NativeOutcome`（含 Soft-MMU 慢路径 `BRK`、别名槽重试与块归属）。
    ///
    /// # Safety
    /// 与 [`Self::run`] 相同，且 `alias_pool` 须与当前地址空间的 `AliasPool` 区间一致。
    pub(in crate::runtime) unsafe fn execute_hosted(
        &mut self,
        executable: &Executable,
        frame: &mut Frame,
        window_base: u64,
        tables: Option<&JumpTables>,
        alias_pool: Option<Range<u64>>,
        force_isb: bool,
    ) -> io::Result<NativeOutcome> {
        Self::prepare_entry(frame, executable.isa(), executable.entry(), window_base)?;
        // SAFETY: `executable.offset` 位于 `mapping.execute` 已发布区间内。
        let address = unsafe {
            executable
                .mapping
                .execute
                .as_ptr()
                .cast::<u8>()
                .add(executable.offset)
        };
        // SAFETY: 与外层调用相同的产物/窗口活期，所有后续入口均来自该已发布产物。
        unsafe {
            self.execute_native(
                ExecutionTarget::Arena { executable, tables },
                frame,
                address as u64,
                alias_pool,
                force_isb,
            )
        }
    }

    /// 在本线程私有 16 KiB 双映射暂存页上执行单个 `SoftMmuMode::SingleStep` 产物。
    ///
    /// # Safety
    /// 与 [`Self::execute_hosted`] 相同；调用期间 `frame.page_table` 须指向存活 `SubpageTable`。
    pub(in crate::runtime) unsafe fn run_single_step(
        &mut self,
        artifact: &Artifact,
        frame: &mut Frame,
        window_base: u64,
        alias_pool: Option<Range<u64>>,
    ) -> io::Result<NativeOutcome> {
        let scratch = match self.scratch.as_mut() {
            Some(scratch) => scratch,
            None => self.scratch.insert(SingleStepScratch::new()?),
        };
        let executable = scratch.publish(artifact)?;
        Self::prepare_entry(frame, executable.isa(), executable.entry(), window_base)?;
        let address = executable.code_address();
        // SAFETY: `executable` 活期覆盖本次原生调用，且其代码已由 `SingleStepScratch::publish` 刷新缓存。
        unsafe {
            self.execute_native(
                ExecutionTarget::Single(&executable),
                frame,
                address,
                alias_pool,
                true,
            )
        }
    }

    fn prepare_entry(
        frame: &mut Frame,
        isa: crate::source::Isa,
        entry: u64,
        window_base: u64,
    ) -> io::Result<()> {
        if frame.isa() != isa {
            return Err(io::Error::other("frame ISA differs from artifact"));
        }
        // 当前 SIMD Q pair 最宽为 32 字节。平移必须保留天然对齐及
        // 对齐块边界，不能因窗口基址改变原生访存的原子性条件。
        if !window_base.is_multiple_of(32) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "guest address window must be 32-byte aligned",
            ));
        }
        if frame.isa().is_x86_family() {
            frame.resolve_noop_flags().map_err(io::Error::other)?;
        }
        frame.window_base = window_base;
        frame.pc = entry;
        Ok(())
    }

    fn clear_transient_frame(frame: &mut Frame) {
        frame.host_sp = 0;
        frame.entry = 0;
        frame.control = 0;
        frame.pending = 0;
        frame.tables = [0; crate::source::Isa::COUNT];
        frame.lookup = [0; crate::source::Isa::COUNT];
        frame.lookup_scratch = [0; 2];
        frame.return_cache = 0;
        frame.interwork = 0;
        frame.helpers = [0; 2];
        frame.page_table = 0;
        frame.soft_mmu_trampoline = 0;
    }

    unsafe fn execute_native(
        &mut self,
        target: ExecutionTarget<'_>,
        frame: &mut Frame,
        base: u64,
        alias_pool: Option<Range<u64>>,
        force_isb: bool,
    ) -> io::Result<NativeOutcome> {
        let original_exit = frame.exit;
        let page_table = frame.page_table;
        let mut address = base;
        let mut exclusive = None;
        loop {
            frame.page_table = page_table;
            let (owner, compile_target, tables, need_isb) = match target {
                ExecutionTarget::Arena { executable, tables } => {
                    let mapping_id = Arc::as_ptr(&executable.mapping) as usize;
                    let current_epoch = executable.mapping.code_epoch.load(Ordering::Acquire);
                    let need_isb = force_isb
                        || self.seen_mapping != mapping_id
                        || self.seen_code_epoch != current_epoch;
                    if need_isb {
                        self.seen_mapping = mapping_id;
                        self.seen_code_epoch = current_epoch;
                    }
                    (
                        ActiveOwner::Arena(Arc::as_ptr(&executable.mapping)),
                        executable.target(),
                        tables,
                        need_isb,
                    )
                }
                ExecutionTarget::Single(scratch) => (
                    ActiveOwner::Single(scratch as *const ScratchExecutable),
                    scratch.target(),
                    None,
                    true,
                ),
            };
            // SAFETY: 外层调用保留同一产物、Frame 和窗口；备用入口由该产物生成。
            let result = unsafe {
                self.registration.execute_raw(
                    owner,
                    compile_target,
                    frame,
                    address,
                    exclusive.is_some(),
                    tables,
                    alias_pool.clone(),
                    need_isb,
                )
            };
            let exit_code = std::mem::take(&mut frame.exit_code);
            let outcome = match result {
                Ok(outcome) => outcome,
                Err(error) => {
                    Self::clear_transient_frame(frame);
                    return Err(error);
                }
            };
            if let Some(outcome) = outcome {
                Self::clear_transient_frame(frame);
                if matches!(
                    ExitKind::decode(frame.exit),
                    Ok((ExitKind::AtomicBegin | ExitKind::AtomicComplete, _))
                ) {
                    frame.exit = original_exit;
                }
                return Ok(outcome);
            }
            let (kind, _) = match ExitKind::decode(frame.exit) {
                Ok(decoded) => decoded,
                Err(error) => {
                    Self::clear_transient_frame(frame);
                    return Err(io::Error::other(error));
                }
            };
            match kind {
                ExitKind::AtomicBegin => {
                    assert!(
                        exclusive.is_none(),
                        "reentrant AtomicBegin at pc={:#x} exit_code={exit_code:#x}",
                        frame.pc
                    );
                    frame.exit = original_exit;
                    exclusive = Some(self.registration.exclusive()?);
                }
                ExitKind::AtomicComplete => {
                    frame.exit = original_exit;
                    drop(exclusive.take());
                }
                _ => {
                    Self::clear_transient_frame(frame);
                    return Self::boundary(frame, kind).map(NativeOutcome::Stop);
                }
            }
            let next_address = match target {
                ExecutionTarget::Arena { executable, .. } => {
                    // 原子出口可能来自跳转表衔接到的另一产物；按出口的宿主地址找回它。
                    // SAFETY: 出口产物由 Code 持有到本次调用的执行许可结束之后。
                    let owner =
                        unsafe { executable.mapping.owner(exit_code) }.map(|(owner, _)| owner);
                    owner.and_then(|owner| {
                        owner
                            .atomic_resume(frame.pc)
                            .map(|offset| owner.code_address() + u64::from(offset))
                    })
                }
                ExecutionTarget::Single(scratch) => scratch
                    .atomic_resume(frame.pc)
                    .map(|offset| scratch.code_address() + u64::from(offset)),
            };
            let Some(next) = next_address else {
                Self::clear_transient_frame(frame);
                return Err(io::Error::other(format!(
                    "missing atomic continuation: pc={:#x} exit_code={exit_code:#x}",
                    frame.pc
                )));
            };
            address = next;
        }
    }

    fn boundary(frame: &mut Frame, kind: ExitKind) -> io::Result<Stop> {
        frame.materialize_flags().map_err(io::Error::other)?;
        if let ExitKind::X86SegmentLoad { segment, selector } = kind {
            frame.seg_selectors[usize::from(segment)] = selector;
            return Ok(Stop::Boundary(kind));
        }
        if matches!(kind, ExitKind::X64Interrupt { .. }) {
            return Ok(Stop::Boundary(kind));
        }
        if kind == ExitKind::X64Breakpoint {
            if !frame.isa().is_x86_family() {
                return Err(io::Error::other(
                    "x86/x64 breakpoint requires an x86-family frame",
                ));
            }
            return Ok(Stop::Fault(Fault::kernel(libc::SIGTRAP)));
        }
        if kind == ExitKind::X64GeneralProtection {
            if !frame.isa().is_x86_family() {
                return Err(io::Error::other(
                    "x86/x64 software fault requires an x86-family frame",
                ));
            }
            let mut fault = Fault::kernel(libc::SIGSEGV);
            // 软件 #GP 使用明确的虚拟数据异常 ESR，不伪造 native PC。
            fault.syndrome = Some(X64_SOFTWARE_GP_ESR);
            return Ok(Stop::Fault(fault));
        }
        if kind == ExitKind::X64DivideError {
            if !frame.isa().is_x86_family() {
                return Err(io::Error::other(
                    "x86/x64 divide fault requires an x86-family frame",
                ));
            }
            return Ok(Stop::Fault(Fault::software(
                libc::SIGFPE,
                linux_raw_sys::general::FPE_INTDIV as i32,
                frame.pc,
            )));
        }
        let fp_fault = match kind {
            // Linux 没有独立的 FPE_FLTDEN，denormal 操作数按无效操作交付。
            ExitKind::X64InvalidOperation | ExitKind::X64DenormalOperand => {
                Some(linux_raw_sys::general::FPE_FLTINV as i32)
            }
            ExitKind::X64InexactResult => Some(linux_raw_sys::general::FPE_FLTRES as i32),
            ExitKind::X64DivideByZero => Some(linux_raw_sys::general::FPE_FLTDIV as i32),
            ExitKind::X64Overflow => Some(linux_raw_sys::general::FPE_FLTOVF as i32),
            ExitKind::X64Underflow => Some(linux_raw_sys::general::FPE_FLTUND as i32),
            _ => None,
        };
        if let Some(code) = fp_fault {
            if !frame.isa().is_x86_family() {
                return Err(io::Error::other(
                    "x86/x64 FP fault requires an x86-family frame",
                ));
            }
            return Ok(Stop::Fault(Fault::software(libc::SIGFPE, code, frame.pc)));
        }
        if kind == ExitKind::StackAlignment {
            if frame.isa() != crate::source::Isa::A64 {
                return Err(io::Error::other("A64 software fault requires an A64 frame"));
            }
            return Ok(Stop::Fault(Fault::software(
                libc::SIGBUS,
                libc::BUS_ADRALN,
                frame.sp,
            )));
        }
        if kind == ExitKind::UndefinedInstruction {
            return Ok(Stop::Fault(Fault::software(
                libc::SIGILL,
                linux_raw_sys::general::ILL_ILLOPC as i32,
                frame.pc,
            )));
        }
        if frame.isa() == crate::source::Isa::X64 && kind == ExitKind::Syscall {
            frame.gpr[1] = frame.pc;
            frame.gpr[11] = frame.flags;
        }
        Ok(Stop::Boundary(kind))
    }
}
