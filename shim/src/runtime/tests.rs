//! 原生执行验证的共同夹具；具体测试按执行职责组织。
use super::*;
use crate::{
    backend::Compiler,
    source::{Isa, Source},
};

mod address_space;
mod arena;
mod atomic;
mod boundary_cost;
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
mod scheduling;
mod signal_info;
mod signal_stack;
mod source_compare;
mod sp_alignment;
mod structure;
mod syscall;
mod target;
mod undefined;
mod x64_atomic;
mod x64_atomic_interop;
mod x64_bitcount;
mod x64_bmi;
mod x64_byteswap;
mod x64_carry;
mod x64_compare_string;
mod x64_conditions;
mod x64_control;
mod x64_cpuid;
mod x64_direction;
mod x64_divide;
mod x64_double_shift;
mod x64_fixture;
mod x64_flags;
mod x64_fx;
mod x64_integer;
mod x64_jump;
mod x64_memory_binary;
mod x64_multiply;
mod x64_mulx;
mod x64_operands;
mod x64_permute;
mod x64_regions;
mod x64_rotate;
mod x64_sequence;
mod x64_shifts;
mod x64_shiftx;
mod x64_sign_extension;
mod x64_simd;
mod x64_stack;
mod x64_string;
mod x64_string_segments;
mod x64_tsc;
mod x64_tso;
mod x64_unary;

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

fn executable(isa: Isa, bytes: &[u8]) -> Executable {
    let source = Source::new(isa, 0x1000, bytes).unwrap();
    let artifact = Compiler::compile(source, target()).unwrap();
    capture(&artifact);
    Arena::new(65536)
        .unwrap()
        .publish(Arc::new(artifact))
        .unwrap()
}

pub(super) fn capture(artifact: &Artifact) {
    assert!(artifact.code().len().is_multiple_of(4));
    for point in artifact.state_points() {
        assert!(point.start <= point.end);
        assert!(point.end as usize <= artifact.code().len());
        if let crate::recovery::Pc::Guest(pc) = point.pc {
            assert!(pc >= artifact.source().start() && pc <= artifact.source().end());
        }
    }
    if let Ok(directory) = std::env::var("SHIM_EMIT_DIR") {
        static INDEX: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let index = INDEX.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::path::Path::new(&directory);
        std::fs::create_dir_all(path).unwrap();
        // 子进程也继承报告目录，进程内计数不能防止它覆盖父进程发射物。
        let stem = format!(
            "{}-{index:02}-{:?}",
            std::process::id(),
            artifact.source().isa()
        );
        std::fs::write(path.join(format!("{stem}.code")), artifact.code()).unwrap();
        capture_source(artifact.source(), &path.join(&stem));
        std::fs::write(
            path.join(format!("{stem}.points")),
            format!("{:#?}", artifact.state_points()),
        )
        .unwrap();
    }
}

fn capture_source(source: &Source, stem: &std::path::Path) {
    let bytes: Vec<_> = source
        .segments()
        .iter()
        .flat_map(|segment| segment.bytes().iter().copied())
        .collect();
    std::fs::write(stem.with_extension("source"), bytes).unwrap();
    if source.segments().len() > 1 {
        let positions: String = source
            .segments()
            .iter()
            .map(|segment| format!("{:#x} {}\n", segment.start(), segment.bytes().len()))
            .collect();
        std::fs::write(stem.with_extension("segments"), positions).unwrap();
    }
}

unsafe fn run(code: &Executable, state: &mut Frame, window: u64) -> io::Result<ExitKind> {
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
