//! 设备计时在停止后只读真实 owner；不添加运行期状态或执行入口。

use super::super::super::Executor;
use crate::source::Isa;
use std::{fs, io, path::Path, sync::Arc};

#[derive(Debug, PartialEq, Eq)]
pub(in crate::runtime) struct CodeObservation {
    // guest入口、owner身份、发射字节、实际来源字节；没有新的强owner。
    pub entries: Vec<(u64, Isa, usize, usize, usize)>,
    pub arena_remaining_bytes: usize,
}

impl Executor {
    pub(in crate::runtime) fn observed_code(&self) -> CodeObservation {
        let code = self.state.code.lock().unwrap();
        let entries = code
            .entries
            .iter()
            .map(|(&(pc, isa), executable)| {
                (
                    pc,
                    isa,
                    Arc::as_ptr(executable) as usize,
                    executable.code_len(),
                    executable.source_byte_len(),
                )
            })
            .collect();
        CodeObservation {
            entries,
            arena_remaining_bytes: code.arena.remaining(),
        }
    }

    pub(in crate::runtime) fn export_observed_code(&self, directory: &Path) -> io::Result<()> {
        fs::create_dir_all(directory)?;
        let code = self.state.code.lock().unwrap();
        for (&(pc, isa), executable) in &code.entries {
            let recovery = executable.decode_recovery().map_err(io::Error::other)?;
            let stem = directory.join(format!("{pc:x}-{isa:?}"));
            fs::write(stem.with_extension("code"), executable.code_bytes())?;
            fs::write(
                stem.with_extension("points"),
                format!("{:#?}", recovery.state_points()),
            )?;
            fs::write(
                stem.with_extension("layouts"),
                format!("{:#?}", recovery.layouts()),
            )?;
            let mut segments = String::new();
            for (index, (start, bytes)) in executable.source_segments().enumerate() {
                let filename = format!("{pc:x}-{isa:?}-{index}.source");
                fs::write(directory.join(&filename), bytes)?;
                segments.push_str(&format!("{start:x} {} {filename}\n", bytes.len()));
            }
            fs::write(stem.with_extension("segments"), segments)?;
        }
        Ok(())
    }
}
