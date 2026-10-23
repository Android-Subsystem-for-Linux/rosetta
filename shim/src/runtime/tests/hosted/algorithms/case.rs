//! 一个原输入的映射与生命周期；执行仍只走公开Executor和真实Queue。
mod check;
mod native;
mod timing;

use super::*;
use native::NativeCode;
use std::{fs::File, os::unix::fs::FileExt};

pub(super) const CODE: u64 = 0x10000;
pub(super) const STACK: u64 = 0x800000;
const DATA: u64 = 2 << 30;
const CODE_OFFSET: u64 = 16 << 20;
const STACK_OFFSET: u64 = 24 << 20;
const DATA_OFFSET: u64 = 32 << 20;

pub(super) struct Case {
    pub(super) kernel: Kernel,
    pub(super) nodes: usize,
    pub(super) repeats: usize,
    pub(super) cpu: usize,
    pub(super) tid: i32,
    pub(super) base: u64,
    pub(super) initialization_ns: u64,
    pub(super) preparation_ns: u64,
    pub(super) fixture: Fixture,
    native: NativeCode,
    file: File,
    pub(super) input: Frame,
    pub(super) data: Vec<u8>,
}

impl Case {
    pub(super) fn new(kernel: Kernel, nodes: usize, cpu: usize, stack_offset: u64) -> Self {
        let started = Instant::now();
        // 含Code::new的fetch stub编译及控制/双页服务初始化，单独报告。
        let mut fixture = Fixture::new(4 << 30);
        let initialization_ns = fixture.executor_initialization_ns;
        let source = kernel.source();
        let data = kernel.data(nodes);
        let file = File::from(rustix::io::fcntl_dupfd_cloexec(&fixture.extra.fd, 0).unwrap());
        rustix::fs::ftruncate(&file, DATA_OFFSET + data.len() as u64).unwrap();
        file.write_all_at(source, CODE_OFFSET).unwrap();
        file.write_all_at(
            &0xd400_0001u32.to_le_bytes(),
            CODE_OFFSET + source.len() as u64,
        )
        .unwrap();
        file.write_all_at(&data, DATA_OFFSET).unwrap();
        file.write_all_at(&[0; 4096], STACK_OFFSET).unwrap();
        for (address, length, protection, offset) in [
            (CODE, PAGE, RX, CODE_OFFSET),
            (STACK, PAGE, RW, STACK_OFFSET),
            (DATA, data.len() as u64, RW, DATA_OFFSET),
        ] {
            fixture.map(address, length, protection, 11, offset, false);
        }
        let native = NativeCode::new(&file, CODE_OFFSET, CODE);
        let base = fixture.executor.observed_window();
        // 页表首触在两路首次批次之外；真实数据和栈访问地址完全相同。
        for offset in (0..data.len()).step_by(4096) {
            unsafe { std::ptr::read_volatile((base + DATA + offset as u64) as *const u8) };
        }
        unsafe { std::ptr::read_volatile((base + STACK) as *const u8) };
        let tid = fixture.start();
        scheduling::pin(cpu, tid);
        let repeats = kernel.repeats(nodes);
        let mut input = Frame::new(Isa::A64);
        input.gpr = std::array::from_fn(|index| 0xa000 + index as u64);
        input.gpr[0] = DATA;
        input.gpr[1] = nodes as u64;
        input.gpr[2] = repeats as u64;
        input.gpr[30] = CODE + source.len() as u64;
        input.pc = CODE;
        input.sp = STACK + stack_offset;
        input.flags = 0xa000_0000;
        input.tls[0] = 0x1234_5678_9abc;
        input.q = std::array::from_fn(|index| [index as u8 + 1; 16]);
        Self {
            kernel,
            nodes,
            repeats,
            cpu,
            tid,
            base,
            initialization_ns,
            preparation_ns: started.elapsed().as_nanos() as u64 - initialization_ns,
            fixture,
            native,
            file,
            input,
            data,
        }
    }

    pub(super) fn finish(self) {
        let Self {
            fixture,
            native,
            file,
            tid,
            ..
        } = self;
        // 原生RX别名和额外FD必须在既有完整资源回收核验之前释放。
        drop(native);
        drop(file);
        fixture.finish(Some(tid));
    }
}
