use super::*;

pub(super) struct Fixture {
    original: Snapshot,
    foreign: Option<Foreign>,
}

struct Foreign {
    base: *mut libc::c_void,
    size: usize,
}

impl Fixture {
    pub fn child(name: &str) -> bool {
        crate::runtime::tests::isolated(&format!("runtime::tests::signal_stack::{name}"))
    }

    pub fn complete() -> ! {
        crate::runtime::tests::isolated_complete()
    }

    pub fn new() -> Self {
        Self {
            original: Snapshot::query(),
            foreign: None,
        }
    }

    pub fn foreign(&mut self) -> Snapshot {
        assert!(self.foreign.is_none());
        let size = 128 * 1024;
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        assert_ne!(base, libc::MAP_FAILED);
        unsafe { base.cast::<u8>().write_bytes(0x5d, size) };
        self.foreign = Some(Foreign { base, size });
        let snapshot = Snapshot {
            base: base as usize,
            size,
            flags: 0,
        };
        snapshot.install();
        assert_eq!(Snapshot::query(), snapshot);
        snapshot
    }

    pub fn assert_foreign_untouched(&self) {
        let mapping = self.foreign.as_ref().unwrap();
        let contents =
            unsafe { std::slice::from_raw_parts(mapping.base.cast::<u8>(), mapping.size) };
        assert!(contents.iter().all(|byte| *byte == 0x5d));
    }

    pub fn trapping_code() -> Arc<Executable> {
        let bytes = 0x9b1b_7230u32.to_le_bytes();
        let source = Source::new(Isa::A64, 0x1000, &bytes[..]).unwrap();
        let artifact = Compiler::compile(source, super::super::target()).unwrap();
        let position = artifact
            .code()
            .as_chunks::<4>()
            .0
            .iter()
            .position(|word| u32::from_le_bytes(*word) & 0xff00_0000 == 0x9b00_0000)
            .unwrap()
            * 4;
        let artifact = Arc::new(artifact.with_trap(position));
        if let Ok(directory) = std::env::var("SHIM_EMIT_DIR") {
            std::fs::create_dir_all(&directory).unwrap();
            let stem = std::path::Path::new(&directory)
                .join(format!("signal-stack-duplicate-{}", std::process::id()));
            std::fs::write(stem.with_extension("code"), artifact.code()).unwrap();
            std::fs::write(stem.with_extension("source"), bytes).unwrap();
            std::fs::write(
                stem.with_extension("points"),
                format!("{:#?}", artifact.state_points()),
            )
            .unwrap();
        }
        Arena::new(65536).unwrap().publish(&artifact).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // 测试中的 ExecutionThread 必须先退出，再恢复测试入口原有的宿主栈。
        self.original.install();
    }
}

impl Drop for Foreign {
    fn drop(&mut self) {
        // Fixture::drop 已经解除内核对 foreign 区域的引用。
        assert_eq!(unsafe { libc::munmap(self.base, self.size) }, 0);
    }
}
