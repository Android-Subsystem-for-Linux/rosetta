//! 设备计时在停止后只读真实 owner；不添加运行期状态或执行入口。

use super::super::super::Executor;
use crate::source::Isa;
use std::{fs, io, path::Path, sync::Arc};

#[derive(Debug, PartialEq, Eq)]
pub(in crate::runtime) struct CodeObservation {
    // guest入口、owner身份、发射字节、实际来源字节；没有新的强owner。
    pub entries: Vec<(u64, Isa, usize, usize, usize)>,
    pub arena_remaining_bytes: usize,
    pub publication_epoch: u64,
}

impl Executor {
    pub(in crate::runtime) fn observed_window(&self) -> u64 {
        self.state.space.lock().unwrap().window_base().unwrap()
    }

    pub(in crate::runtime) fn observed_code(&self) -> CodeObservation {
        let code = self.state.code.lock().unwrap();
        let entries = code
            .entries
            .iter()
            .map(|(&(pc, isa), executable)| {
                let artifact = executable.artifact();
                (
                    pc,
                    isa,
                    Arc::as_ptr(executable) as usize,
                    artifact.code().len(),
                    artifact.source().byte_len(),
                )
            })
            .collect();
        CodeObservation {
            entries,
            arena_remaining_bytes: code.arena.remaining(),
            publication_epoch: code.native.publication_epoch(),
        }
    }

    pub(in crate::runtime) fn export_observed_code(&self, directory: &Path) -> io::Result<()> {
        fs::create_dir_all(directory)?;
        let code = self.state.code.lock().unwrap();
        for (&(pc, isa), executable) in &code.entries {
            let artifact = executable.artifact();
            let stem = directory.join(format!("{pc:x}-{isa:?}"));
            fs::write(stem.with_extension("code"), artifact.code())?;
            fs::write(
                stem.with_extension("points"),
                format!("{:#?}", artifact.state_points()),
            )?;
            fs::write(
                stem.with_extension("layouts"),
                format!("{:#?}", artifact.layouts()),
            )?;
            let mut segments = String::new();
            for (index, segment) in artifact.source().segments().iter().enumerate() {
                let filename = format!("{pc:x}-{isa:?}-{index}.source");
                fs::write(directory.join(&filename), segment.bytes())?;
                segments.push_str(&format!(
                    "{:x} {} {filename}\n",
                    segment.start(),
                    segment.bytes().len()
                ));
            }
            fs::write(stem.with_extension("segments"), segments)?;
        }
        Ok(())
    }
}
