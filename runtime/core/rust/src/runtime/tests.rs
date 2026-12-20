//! 原生执行验证的共同夹具；具体测试按执行职责组织。
pub(super) use super::emission::{capture, capture_source, with_emit_dir};
use super::*;
use crate::{
    backend::Compiler,
    source::{Isa, Source},
};

mod address_space;
mod arena;
mod atomic;
mod cache;
mod call_region;
mod context_faults;
mod control_drain;
mod control_mask;
mod control_nested;
mod control_signals;
mod counter;
mod dit;
mod exclusive;
mod execution;
mod faults;
mod filter;
mod host_signals;
mod hosted;
mod interrupt;
mod local_wake;
mod memory;
mod native;
mod notice;
#[path = "../../tests/support/registers.rs"]
mod occupancy;
mod pipe;
mod protocol_geometry;
mod pstate;
mod ptrace;
mod queue;
mod recovery;
mod regions;
mod registers;
mod reservation;
mod rmw;
mod signal_info;
mod signal_stack;
mod source_compare;
mod sp_alignment;
mod structure;
mod syscall;
mod target;
mod tracee_spawn;
mod undefined;
mod x64_atomic;
mod x64_atomic_interop;
mod x64_avx;
mod x64_bitcount;
mod x64_bmi;
mod x64_byteswap;
mod x64_carry;
mod x64_compare_string;
mod x64_conditions;
mod x64_control;
mod x64_cpuid;
mod x64_crc32;
mod x64_crypto;
mod x64_direction;
mod x64_divide;
mod x64_double_shift;
mod x64_extract;
mod x64_fixture;
mod x64_flags;
mod x64_fp;
mod x64_fx;
mod x64_hash;
mod x64_integer;
mod x64_jump;
mod x64_liveness;
mod x64_memory_binary;
mod x64_mmx;
mod x64_multiply;
mod x64_mulx;
mod x64_operands;
mod x64_ordering;
mod x64_permute;
mod x64_regions;
mod x64_rotate;
mod x64_sequence;
mod x64_shadow;
mod x64_shifts;
mod x64_shiftx;
mod x64_sign_extension;
mod x64_simd;
mod x64_stack;
mod x64_string;
mod x64_string_compare;
mod x64_string_segments;
mod x64_tsc;
mod x64_unary;
mod x64_xsave;
mod x64_ymm;
mod x87_arithmetic;
mod x87_compare;
mod x87_integer_load;
mod x87_narrow;
mod x87_round_integral;
mod x87_sqrt;
mod x87_stack;

#[repr(align(32))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Bytes<const N: usize>([u8; N]);

impl<const N: usize> std::ops::Deref for Bytes<N> {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl<const N: usize> std::ops::DerefMut for Bytes<N> {
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.0
    }
}

/// 只保留架构状态：物化 RFLAGS（延迟记录与 Frame.flags 是同一 RFLAGS 的两种表示），
/// 忽略出口描述和每个夹具不同的窗口基址。
fn architectural(mut state: Frame) -> Frame {
    state.materialize_flags().unwrap();
    state.exit = 0;
    state.window_base = 0;
    state
}

fn target() -> crate::target::Target {
    let features = crate::target::A64Features::new(false, false);
    crate::target::Target::new(features, features)
        .unwrap()
        .with_x64_address_width(crate::target::X64AddressWidth::Bits48)
}

fn frame(isa: Isa) -> Frame {
    let mut frame = Frame::new(isa);
    frame.gpr = core::array::from_fn(|i| 0x1234_5678_0000_0000 | (i as u64 * 0x10101));
    frame.q = core::array::from_fn(|i| core::array::from_fn(|j| (i * 7 + j) as u8));
    frame.sp = 0x1234_abc0;
    frame.tls = [0x1111, 0x2222, 0x3333, 0x4444];
    frame
}

fn executable(isa: Isa, bytes: &[u8]) -> Arc<Executable> {
    let source = Source::new(isa, 0x1000, bytes).unwrap();
    let artifact = Compiler::compile(source, target()).unwrap();
    capture(&artifact);
    Arena::new(65536).unwrap().publish(&artifact).unwrap()
}

fn child_test(module: &str, name: &str) -> std::process::Command {
    let (_, module) = module.split_once("::").unwrap();
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command.args(["--exact", &format!("{module}::{name}"), "--test-threads=1"]);
    command
}

/// 以限时轮询执行子进程；超时则强制终止并连同标准输出/错误一并失败报告。
pub(in crate::runtime) fn run_child_with_timeout(
    mut command: std::process::Command,
    label: &str,
    timeout: std::time::Duration,
) -> std::process::Output {
    use std::{process::Stdio, time::Instant};
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + timeout;
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            child.kill().unwrap();
            let output = child.wait_with_output().unwrap();
            panic!(
                "{label} deadline: {} {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    child.wait_with_output().unwrap()
}

/// 在独立进程里只运行 `test`（相对 crate 根的测试路径），超时则杀掉并报告完整输出。
/// 当前进程就是那次运行时返回 false；子测试以 [`isolated_complete`] 结束。
pub(in crate::runtime) fn isolated(test: &str) -> bool {
    isolated_with_args(test, &[])
}

pub(in crate::runtime) fn isolated_with_args(test: &str, extra_args: &[&str]) -> bool {
    const MARKER: &str = "SHIM_ISOLATED_TEST";
    if std::env::var(MARKER).as_deref() == Ok(test) {
        return false;
    }
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", test])
        .args(extra_args)
        .args(["--test-threads=1", "--nocapture"])
        .env(MARKER, test);
    let output = run_child_with_timeout(command, test, std::time::Duration::from_secs(30));
    assert_eq!(
        output.status.code(),
        Some(73),
        "{test} {:?}: {} {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    eprint!("{}", String::from_utf8_lossy(&output.stderr));
    true
}

/// 子测试的成功出口；非零码排除 `--exact` 拼错、零项测试退出 0 的伪通过。
pub(in crate::runtime) fn isolated_complete() -> ! {
    // SAFETY: 调用方已 join 自己的线程并回收子进程，直接退出不丢失需要的析构。
    unsafe { libc::_exit(73) }
}

/// 临时修改当前线程信号屏蔽字，并在析构时恢复旧屏蔽字。
pub(in crate::runtime) struct SigMaskGuard(libc::sigset_t);

impl SigMaskGuard {
    pub(in crate::runtime) fn apply(action: i32, signals: impl IntoIterator<Item = i32>) -> Self {
        let set = crate::runtime::signal::mask::sigset_with(signals);
        let mut previous = crate::runtime::signal::mask::sigset_with([]);
        crate::runtime::signal::mask::pthread_sigmask(action, &set, Some(&mut previous)).unwrap();
        Self(previous)
    }

    pub(in crate::runtime) fn previous(&self) -> &libc::sigset_t {
        &self.0
    }
}

impl Drop for SigMaskGuard {
    fn drop(&mut self) {
        crate::runtime::signal::mask::pthread_sigmask(libc::SIG_SETMASK, &self.0, None).unwrap();
    }
}

pub(in crate::runtime) unsafe fn run(
    code: &Executable,
    state: &mut Frame,
    window: u64,
) -> io::Result<ExitKind> {
    let result = unsafe { ExecutionThread::new()?.run(code, state, window) }?;
    match result {
        Stop::Boundary(kind) => Ok(kind),
        Stop::Fault(fault) => Err(io::Error::other(format!("unexpected fault {fault:?}"))),
        Stop::Interrupted => Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "unexpected native control notice",
        )),
    }
}

pub(in crate::runtime) fn assert_cached_load(
    package: &crate::backend::MaterializedPackage,
    address: u64,
    value: u64,
) {
    let mut arena = Arena::new(65536).unwrap();
    let executable = arena.publish_materialized(package).unwrap();
    let mut window = Bytes::<65536>([0; 65536]);
    window.0[address as usize..address as usize + 8].copy_from_slice(&value.to_le_bytes());
    let mut state = Frame::new(Isa::A64);
    let kind = unsafe { run(&executable, &mut state, window.0.as_ptr() as u64) }.unwrap();
    assert_eq!(kind, ExitKind::Fallthrough);
    assert_eq!(state.gpr[0], value);
}

pub(in crate::runtime) fn assert_cached_x64_call(
    package: &crate::backend::MaterializedPackage,
    target: u64,
    link: u64,
) {
    let mut arena = Arena::new(65536).unwrap();
    let executable = arena.publish_materialized(package).unwrap();
    let window = Bytes::<65536>([0; 65536]);
    let mut state = Frame::new(Isa::X64);
    state.gpr[4] = 0x8000;
    let kind = unsafe { run(&executable, &mut state, window.0.as_ptr() as u64) }.unwrap();
    assert_eq!(kind, ExitKind::Call);
    assert_eq!(state.pc, target);
    assert_eq!(state.gpr[4], 0x7ff8);
    assert_eq!(
        u64::from_le_bytes(window.0[0x7ff8..0x8000].try_into().unwrap()),
        link
    );
}

pub(in crate::runtime) fn assert_cached_call(
    package: &crate::backend::MaterializedPackage,
    target: u64,
    link: u64,
) {
    let mut arena = Arena::new(65536).unwrap();
    let executable = arena.publish_materialized(package).unwrap();
    let window = Bytes::<64>([0; 64]);
    let mut state = Frame::new(Isa::A64);
    let kind = unsafe { run(&executable, &mut state, window.0.as_ptr() as u64) }.unwrap();
    assert_eq!(kind, ExitKind::Call);
    assert_eq!(state.pc, target);
    assert_eq!(state.gpr[30], link);
}

pub(in crate::runtime) fn assert_cached_jump(
    package: &crate::backend::MaterializedPackage,
    target: u64,
) {
    let mut arena = Arena::new(65536).unwrap();
    let executable = arena.publish_materialized(package).unwrap();
    let window = Bytes::<64>([0; 64]);
    let mut state = Frame::new(Isa::A64);
    let kind = unsafe { run(&executable, &mut state, window.0.as_ptr() as u64) }.unwrap();
    assert_eq!(kind, ExitKind::Jump);
    assert_eq!(state.pc, target);
}

pub(in crate::runtime) fn assert_cached_local_return(
    package: &crate::backend::MaterializedPackage,
    expected_pc: u64,
) {
    let mut arena = Arena::new(65536).unwrap();
    let executable = arena.publish_materialized(package).unwrap();
    let window = Bytes::<64>([0; 64]);
    let mut state = Frame::new(Isa::A64);
    state.gpr[0] = 1;
    let kind = unsafe { run(&executable, &mut state, window.0.as_ptr() as u64) }.unwrap();
    assert_eq!(kind, ExitKind::Syscall);
    assert_eq!(state.pc, expected_pc);
}

pub(in crate::runtime) fn assert_cached_return_value(
    package: &crate::backend::MaterializedPackage,
    expected: u64,
) {
    let mut arena = Arena::new(65536).unwrap();
    let executable = arena.publish_materialized(package).unwrap();
    let window = Bytes::<64>([0; 64]);
    let mut state = Frame::new(Isa::A64);
    let kind = unsafe { run(&executable, &mut state, window.0.as_ptr() as u64) }.unwrap();
    assert_eq!(kind, ExitKind::Return);
    assert_eq!(state.pc, 0);
    assert_eq!(state.gpr[0], expected);
}

pub(in crate::runtime) fn assert_cached_return(package: &crate::backend::MaterializedPackage) {
    let mut words = vec![0xd503_201fu32; crate::runtime::cache::MIN_INSTRUCTIONS];
    words.push(0xd65f_03c0);
    let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    assert_eq!(
        package.source,
        Source::new(Isa::A64, package.entry, bytes).unwrap()
    );
    let mut arena = Arena::new(65536).unwrap();
    let executable = arena.publish_materialized(package).unwrap();
    let window = Bytes::<64>([0; 64]);
    let mut state = Frame::new(Isa::A64);
    let kind = unsafe { run(&executable, &mut state, window.0.as_ptr() as u64) }.unwrap();
    assert_eq!(kind, ExitKind::Return);
    assert_eq!(state.pc, 0);
}
