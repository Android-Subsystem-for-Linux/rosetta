//! 整数访存的设备矩阵；源编码、发射码和恢复布局随报告保留。

mod address_recovery;
mod base_reuse;
mod families;
mod faults;
mod matrix;
mod native;
mod precise;
mod prefetch;
mod writeback;

use crate::runtime::tests::target;
use crate::runtime::*;
use crate::{
    backend::Compiler,
    source::{Isa, Source},
};

const PC: u64 = 0x1000;
const BANK: [u32; 8] = [0, 1, 16, 17, 18, 27, 28, 31];

// 与地址相关的数据用于发现落在窗口内的错误寻址，不能用重复字节自证。
fn memory<const N: usize>() -> super::Bytes<N> {
    super::Bytes(core::array::from_fn(|i| {
        ((i * 73) ^ (i >> 3) ^ (i >> 11)) as u8
    }))
}

fn initial() -> Frame {
    let mut frame = Frame::new(Isa::A64);
    frame.gpr = core::array::from_fn(|i| 0x1234_5678_8000_0000 | (i as u64 * 0x0101_0101));
    frame.q = core::array::from_fn(|i| core::array::from_fn(|j| (i * 7 + j * 13) as u8));
    frame.flags = 0xb000_0000;
    frame.fpcr = 0x0040_0000;
    frame.fpsr = 0x0800_0000;
    frame.tls = [11, 22, 33, 44];
    frame.sp = 512;
    frame
}

fn set_base(frame: &mut Frame, index: u32, value: u64) {
    if index == 31 {
        frame.sp = value;
    } else {
        frame.gpr[index as usize] = value;
    }
}

fn architectural_eq(actual: &Frame, expected: &Frame) {
    assert_eq!(actual.gpr, expected.gpr);
    assert_eq!(actual.sp, expected.sp);
    assert_eq!(actual.pc, expected.pc);
    assert_eq!(actual.flags, expected.flags);
    assert_eq!(actual.q, expected.q);
    assert_eq!(actual.tls, expected.tls);
    assert_eq!((actual.fpcr, actual.fpsr), (expected.fpcr, expected.fpsr));
}

struct Harness {
    arena: Arena,
    thread: ExecutionThread,
    name: &'static str,
    code: Vec<u8>,
    source: Vec<u8>,
    points: String,
    count: usize,
}

impl Harness {
    fn new(name: &'static str) -> Self {
        Self {
            arena: Arena::new(4 << 20).unwrap(),
            thread: ExecutionThread::new().unwrap(),
            name,
            code: Vec::new(),
            source: Vec::new(),
            points: String::new(),
            count: 0,
        }
    }

    fn artifact(&self, word: u32) -> Artifact {
        Compiler::compile(
            Source::new(Isa::A64, PC, &word.to_le_bytes()[..]).unwrap(),
            target(),
        )
        .unwrap()
    }

    fn publish(&mut self, word: u32, artifact: Artifact) -> Arc<Executable> {
        use std::fmt::Write;
        writeln!(
            self.points,
            "case={} source={word:08x} code_start={} code_size={}\n{:#?}\n{:#?}",
            self.count,
            self.code.len(),
            artifact.code().len(),
            artifact.state_points(),
            artifact.layouts()
        )
        .unwrap();
        self.count += 1;
        self.code.extend_from_slice(artifact.code());
        self.source.extend_from_slice(&word.to_le_bytes());
        self.arena.publish(&artifact).unwrap()
    }

    fn execute(&mut self, word: u32, frame: &mut Frame, memory: &mut [u8]) -> Stop {
        let artifact = self.artifact(word);
        let executable = self.publish(word, artifact);
        unsafe {
            self.thread
                .run(&executable, frame, memory.as_mut_ptr() as u64)
        }
        .unwrap()
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        if let Ok(directory) = std::env::var("SHIM_EMIT_DIR") {
            let directory = std::path::Path::new(&directory);
            std::fs::create_dir_all(directory).unwrap();
            let stem = format!("{}-memory-{}", std::process::id(), self.name);
            std::fs::write(directory.join(format!("{stem}.code")), &self.code).unwrap();
            std::fs::write(directory.join(format!("{stem}.source")), &self.source).unwrap();
            std::fs::write(directory.join(format!("{stem}.points")), &self.points).unwrap();
        }
        eprintln!(
            "memory {}: {} executed cases, {} emitted bytes",
            self.name,
            self.count,
            self.code.len()
        );
    }
}

fn loaded(bytes: &[u8], size: u32, opc: u32) -> u64 {
    let bits = 8 << size;
    let mut value = [0u8; 8];
    value[..1 << size].copy_from_slice(&bytes[..1 << size]);
    let value = u64::from_le_bytes(value);
    if opc >= 2 {
        let signed = ((value << (64 - bits)) as i64 >> (64 - bits)) as u64;
        if opc == 3 {
            u64::from(signed as u32)
        } else {
            signed
        }
    } else {
        value
    }
}
