//! 按需启用的产物捕获；文件位于测试目录，不进入生产编译指纹。
use crate::{backend::Artifact, runtime::Executable};
use std::sync::atomic::{AtomicUsize, Ordering};

static INDEX: AtomicUsize = AtomicUsize::new(0);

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
        let index = INDEX.fetch_add(1, Ordering::Relaxed);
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

pub(super) fn capture_published(executable: &Executable) {
    if let Ok(directory) = std::env::var("SHIM_EMIT_DIR") {
        let index = INDEX.load(Ordering::Relaxed) - 1;
        let stem = format!(
            "{}-{index:02}-{:?}",
            std::process::id(),
            executable.artifact().source().isa()
        );
        let address = executable.mapping.execute.as_ptr() as usize + executable.offset;
        std::fs::write(
            std::path::Path::new(&directory).join(format!("{stem}.address")),
            format!(
                "entry={:#x}\naddress={address:#x}\ncode_len={}\n",
                executable.artifact().entry(),
                executable.artifact().code().len()
            ),
        )
        .unwrap();
    }
}

pub(super) fn capture_source(source: &crate::source::Source, stem: &std::path::Path) {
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
