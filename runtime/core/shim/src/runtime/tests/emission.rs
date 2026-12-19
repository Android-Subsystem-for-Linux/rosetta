//! 按需启用的产物捕获；文件位于测试目录，不进入生产编译指纹。
use crate::{
    backend::{Artifact, MaterializedPackage, RecoveryTable, StatePoint},
    runtime::Executable,
    source::Source,
};
use std::sync::atomic::{AtomicUsize, Ordering};

static INDEX: AtomicUsize = AtomicUsize::new(0);

pub(super) fn capture(artifact: &Artifact) {
    capture_parts(artifact.source(), artifact.code(), artifact.state_points());
}

pub(super) fn capture_cached(package: &MaterializedPackage) {
    let table = RecoveryTable::decode(package.entry, &package.recovery)
        .expect("cached recovery table decodes under emission capture");
    capture_parts(&package.source, &package.code, table.state_points());
}

pub(in crate::runtime) fn with_emit_dir(write: impl FnOnce(&std::path::Path)) {
    if let Ok(directory) = std::env::var("SHIM_EMIT_DIR") {
        let path = std::path::Path::new(&directory);
        std::fs::create_dir_all(path).unwrap();
        write(path);
    }
}

fn capture_parts(source: &Source, code: &[u8], points: &[StatePoint]) {
    assert!(code.len().is_multiple_of(4));
    for point in points {
        assert!(point.start <= point.end);
        assert!(point.end as usize <= code.len());
        if let crate::recovery::Pc::Guest(pc) = point.pc {
            assert!(pc >= source.start() && pc <= source.end());
        }
    }
    with_emit_dir(|path| {
        let index = INDEX.fetch_add(1, Ordering::Relaxed);
        // 子进程也继承报告目录，进程内计数不能防止它覆盖父进程发射物。
        let stem = format!("{}-{index:02}-{:?}", std::process::id(), source.isa());
        std::fs::write(path.join(format!("{stem}.code")), code).unwrap();
        capture_source(source, &path.join(&stem));
        std::fs::write(path.join(format!("{stem}.points")), format!("{points:#?}")).unwrap();
    });
}

pub(super) fn capture_published(executable: &Executable) {
    with_emit_dir(|path| {
        let index = INDEX.load(Ordering::Relaxed) - 1;
        let stem = format!("{}-{index:02}-{:?}", std::process::id(), executable.isa());
        let address = executable.mapping.execute.as_ptr() as usize + executable.offset;
        std::fs::write(
            path.join(format!("{stem}.address")),
            format!(
                "entry={:#x}\naddress={address:#x}\ncode_len={}\n",
                executable.entry(),
                executable.code_len()
            ),
        )
        .unwrap();
    });
}

pub(super) fn capture_source(source: &Source, stem: &std::path::Path) {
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
