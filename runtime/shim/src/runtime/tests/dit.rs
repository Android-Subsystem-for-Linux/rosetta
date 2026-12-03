//! 真实 FEAT_DIT 正向执行；必须显式选用具备该特性的环境。
//! 这些测试只验证状态与执行功能，不证明数据无关时序。

use super::*;
use crate::{
    backend::Artifact,
    target::{A64Features, Target},
};

mod cases;
mod faults;
mod host;
mod normal;
mod recovery;
mod recovery_register;

use cases::Case;

const PC: u64 = 0x1000;
const DIT: u64 = 1 << 24;
const NZCV: u64 = 0xf000_0000;
const INITIAL_NZCV: u64 = 0x9000_0000;
const ADDED_NZCV: u64 = 0x6000_0000;
const OPAQUE: [u64; 2] = [0x9d63_b58a_04c3_6a91, 0x42e7_c19b_0a95_d26e];

fn require_dit() {
    let hwcap = unsafe { libc::getauxval(libc::AT_HWCAP) };
    assert_ne!(hwcap & libc::HWCAP_DIT, 0, "requires real kernel HWCAP_DIT");
}

fn input(dit: bool, opaque: u64) -> Frame {
    assert_eq!(opaque & (NZCV | DIT), 0);
    let mut state = frame(Isa::A64);
    state.gpr[0] = u64::MAX;
    state.gpr[1] = 1;
    state.pc = PC;
    state.flags = opaque | INITIAL_NZCV | if dit { DIT } else { 0 };
    state.fpcr = 0x0040_0000;
    state.fpsr = 0x0800_0000;
    state
}

fn assert_frame(actual: &Frame, expected: &Frame) {
    assert_eq!(actual.gpr, expected.gpr);
    assert_eq!(actual.sp, expected.sp);
    assert_eq!(actual.pc, expected.pc);
    assert_eq!(actual.flags, expected.flags);
    assert_eq!(actual.tls, expected.tls);
    assert_eq!(actual.q, expected.q);
    assert_eq!((actual.fpcr, actual.fpsr), (expected.fpcr, expected.fpsr));
    assert_eq!(actual.deferred, expected.deferred);
    assert_eq!(actual.isa(), expected.isa());
    assert_eq!((actual.host_sp, actual.entry), (0, 0));
}

fn compile(words: &[u32]) -> Artifact {
    let features = A64Features::new(true, false);
    let target = Target::new(features, features).unwrap();
    let bytes: Vec<_> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    Compiler::compile(Source::new(Isa::A64, PC, bytes).unwrap(), target).unwrap()
}

fn record(name: &str, code: &Executable, observation: &str) {
    if let Ok(directory) = std::env::var("SHIM_EMIT_DIR") {
        let directory = std::path::Path::new(&directory);
        std::fs::create_dir_all(directory).unwrap();
        let stem = format!("dit-{}-{name}", std::process::id());
        let source = code.source_for_test();
        let recovery = code.decode_recovery().unwrap();
        capture_source(&source, &directory.join(&stem));
        std::fs::write(directory.join(format!("{stem}.code")), code.code_bytes()).unwrap();
        std::fs::write(
            directory.join(format!("{stem}.points")),
            format!(
                "target={:?}\n{:#?}\n{:#?}\n{observation}",
                code.target(),
                recovery.state_points(),
                recovery.layouts()
            ),
        )
        .unwrap();
    }
}

fn publish(arena: &mut Arena, name: &str, words: &[u32]) -> Arc<Executable> {
    let artifact = compile(words);
    let code = arena.publish(&artifact).unwrap();
    record(name, &code, "");
    code
}

fn msr_immediate(immediate: u32) -> u32 {
    assert!(immediate < 16);
    0xd503_405f | (immediate << 8)
}

fn native_address(code: &Executable, offset: usize) -> u64 {
    code.mapping.execute.as_ptr() as u64 + code.offset as u64 + offset as u64
}
