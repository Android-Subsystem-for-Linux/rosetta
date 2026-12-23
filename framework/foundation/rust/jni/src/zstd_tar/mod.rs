//! Streaming `.tar.zst` extractor backed by `pread` over an owned file descriptor slice (e.g. an
//! uncompressed APK `AssetFileDescriptor`), `asl_zstd::StreamReader`, `tar::Archive`, and
//! `tempfile::NamedTempFile`.

use std::{
    collections::HashSet,
    fs, io,
    path::{Component, Path, PathBuf},
};

use asl_zstd::StreamReader;
use rustix::fs::{Mode, fchmod};
use tar::Archive;
use tempfile::NamedTempFile;
use thiserror::Error;

use crate::fd_slice::{FdSliceReader, dup_borrowed_fd};

const MAX_ALLOWED_WINDOW_LOG: u32 = 27;

#[derive(Debug, Error, uniffi::Error)]
pub enum ZstdTarError {
    #[error("Invalid zstd tar argument: {detail}")]
    InvalidArgument { detail: String },
    #[error("Corrupt zstd tar archive: {detail}")]
    Corrupt { detail: String },
    #[error("Zstd tar I/O error (errno={errno}): {detail}")]
    Io { errno: i32, detail: String },
}

/// Streams a Zstd-compressed tar archive from `[start_offset .. start_offset + length)` of
/// `source_fd`, atomically extracting matching single-segment regular files into `dest_dir`.
///
/// When `allowed_names` is empty, all regular files in the archive are extracted; when non-empty,
/// unmatched members are drained in-stream by `tar::Archive` so Zstd's sliding window stays intact
/// for subsequent members while writing only requested files to disk.
#[uniffi::export]
pub fn extract_zstd_tar_from_fd(
    source_fd: i32,
    start_offset: u64,
    length: u64,
    dest_dir: String,
    allowed_names: Vec<String>,
    max_window_log: u32,
    read_only: bool,
) -> Result<Vec<String>, ZstdTarError> {
    let end_offset = validate_args(source_fd, start_offset, length, &dest_dir, max_window_log)?;
    let dup_fd =
        dup_borrowed_fd(source_fd).map_err(|(errno, detail)| ZstdTarError::Io { errno, detail })?;
    let dest_path = PathBuf::from(&dest_dir);
    fs::create_dir_all(&dest_path)
        .map_err(|err| map_fs_err(&format!("create_dir_all {dest_dir}"), err))?;

    let slice = FdSliceReader::new(dup_fd, start_offset, end_offset);
    let stream =
        StreamReader::new(slice, max_window_log).map_err(|err| ZstdTarError::InvalidArgument {
            detail: format!("init zstd stream decompressor: {err}"),
        })?;
    let filter: Option<HashSet<String>> =
        (!allowed_names.is_empty()).then(|| allowed_names.into_iter().collect());

    let mut archive = Archive::new(stream);
    let mut seen = HashSet::new();
    let mut extracted = Vec::new();
    {
        let entries = archive
            .entries()
            .map_err(|err| map_stream_err("read tar entries", err))?;

        for entry_res in entries {
            let mut entry = entry_res.map_err(|err| map_stream_err("read tar header", err))?;
            let entry_type = entry.header().entry_type();
            if entry_type.is_dir() {
                continue;
            }
            if !entry_type.is_file() {
                return Err(ZstdTarError::Corrupt {
                    detail: format!("unsupported tar entry type {entry_type:?}"),
                });
            }
            let raw_path = entry
                .path()
                .map_err(|err| map_stream_err("decode tar entry path", err))?;
            let name = validate_safe_basename(&raw_path)?;
            if !seen.insert(name.clone()) {
                return Err(ZstdTarError::Corrupt {
                    detail: format!("duplicate tar entry {name:?}"),
                });
            }
            if filter
                .as_ref()
                .is_some_and(|allowed| !allowed.contains(&name))
            {
                continue;
            }

            extract_entry_atomically(&mut entry, &dest_path, &name, read_only)?;
            extracted.push(name);
        }
    }

    // Drain any remaining bytes after tar's end-of-archive blocks so truncated or corrupt Zstd
    // frame trailers are always rejected.
    let mut reader = archive.into_inner();
    io::copy(&mut reader, &mut io::sink())
        .map_err(|err| map_stream_err("verify zstd stream trailer", err))?;

    extracted.sort();
    Ok(extracted)
}

fn extract_entry_atomically<R: io::Read>(
    entry: &mut R,
    dest_path: &Path,
    name: &str,
    read_only: bool,
) -> Result<(), ZstdTarError> {
    let mut tmp = NamedTempFile::new_in(dest_path)
        .map_err(|err| map_fs_err(&format!("create temp file in {}", dest_path.display()), err))?;
    io::copy(entry, &mut tmp).map_err(|err| map_stream_err(&format!("extract {name}"), err))?;
    if read_only {
        fchmod(tmp.as_file(), Mode::RUSR)
            .map_err(|err| map_fs_err(&format!("fchmod 0400 {name}"), io::Error::from(err)))?;
    }
    tmp.as_file()
        .sync_all()
        .map_err(|err| map_fs_err(&format!("sync {name}"), err))?;
    let final_path = dest_path.join(name);
    tmp.persist(&final_path)
        .map_err(|err| map_fs_err(&format!("persist {}", final_path.display()), err.error))?;
    Ok(())
}

fn validate_args(
    source_fd: i32,
    start_offset: u64,
    length: u64,
    dest_dir: &str,
    max_window_log: u32,
) -> Result<u64, ZstdTarError> {
    if source_fd < 0 {
        return Err(ZstdTarError::InvalidArgument {
            detail: format!("negative fd {source_fd}"),
        });
    }
    if dest_dir.is_empty() {
        return Err(ZstdTarError::InvalidArgument {
            detail: "dest_dir must not be empty".to_owned(),
        });
    }
    if !(10..=MAX_ALLOWED_WINDOW_LOG).contains(&max_window_log) {
        return Err(ZstdTarError::InvalidArgument {
            detail: format!(
                "max_window_log {max_window_log} out of range 10..={MAX_ALLOWED_WINDOW_LOG}"
            ),
        });
    }
    let end = start_offset
        .checked_add(length)
        .ok_or_else(|| ZstdTarError::InvalidArgument {
            detail: format!("slice overflow: offset={start_offset}, length={length}"),
        })?;
    if end > i64::MAX as u64 {
        return Err(ZstdTarError::InvalidArgument {
            detail: format!("slice end {end} exceeds off_t range"),
        });
    }
    Ok(end)
}

fn validate_safe_basename(path: &Path) -> Result<String, ZstdTarError> {
    let mut normal_name: Option<&str> = None;
    for comp in path.components() {
        match comp {
            Component::CurDir => continue,
            Component::Normal(seg) if normal_name.is_none() => {
                let text = seg.to_str().ok_or_else(|| ZstdTarError::Corrupt {
                    detail: format!("non-UTF-8 tar entry path {path:?}"),
                })?;
                if text.is_empty()
                    || text == "."
                    || text == ".."
                    || text.contains(['/', '\\', '\0'])
                {
                    return Err(ZstdTarError::Corrupt {
                        detail: format!("unsafe tar entry name {path:?}"),
                    });
                }
                normal_name = Some(text);
            }
            _ => {
                return Err(ZstdTarError::Corrupt {
                    detail: format!("unsafe tar entry path {path:?}"),
                });
            }
        }
    }
    normal_name
        .map(str::to_owned)
        .ok_or_else(|| ZstdTarError::Corrupt {
            detail: format!("empty tar entry path {path:?}"),
        })
}

fn map_stream_err(op: &str, err: io::Error) -> ZstdTarError {
    if let Some(errno) = err.raw_os_error() {
        return ZstdTarError::Io {
            errno,
            detail: format!("{op}: {err}"),
        };
    }
    ZstdTarError::Corrupt {
        detail: format!("{op}: {err}"),
    }
}

fn map_fs_err(op: &str, err: io::Error) -> ZstdTarError {
    ZstdTarError::Io {
        errno: err.raw_os_error().unwrap_or(libc::EIO),
        detail: format!("{op}: {err}"),
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::PermissionsExt;

    use asl_zstd::FrameCompressor;
    use tar::{Builder, EntryType, Header};
    use tempfile::TempDir;

    use super::*;

    fn compress_tar(tar_bytes: &[u8]) -> Vec<u8> {
        let mut comp = FrameCompressor::new(3).unwrap();
        let mut out = Vec::new();
        comp.compress_into(tar_bytes, &mut out).unwrap();
        out
    }

    fn write_memfd_file(data: &[u8]) -> NamedTempFile {
        let mut f = NamedTempFile::new().unwrap();
        f.write_all(data).unwrap();
        f.flush().unwrap();
        f
    }

    fn build_tar_bytes(entries: &[(&str, EntryType, &[u8])]) -> Vec<u8> {
        let mut builder = Builder::new(Vec::new());
        for &(name, kind, body) in entries {
            let mut header = Header::new_ustar();
            header.set_entry_type(kind);
            header.set_size(body.len() as u64);
            header.set_mode(0o644);
            // Set raw name bytes directly so we can test unsafe paths like `../evil` and `/abs`.
            let name_bytes = name.as_bytes();
            header.as_ustar_mut().unwrap().name[..name_bytes.len()].copy_from_slice(name_bytes);
            if kind == EntryType::Symlink || kind == EntryType::Link {
                header.as_ustar_mut().unwrap().linkname[..4].copy_from_slice(b"dest");
            }
            header.set_cksum();
            builder.append(&header, body).unwrap();
        }
        builder.into_inner().unwrap()
    }

    #[test]
    fn selective_and_full_extraction_work_from_sliced_fd() {
        let tar_bytes = build_tar_bytes(&[
            ("a.so", EntryType::Regular, b"alpha-body"),
            ("./b.so", EntryType::Regular, b"beta-body"),
        ]);
        let compressed = compress_tar(&tar_bytes);
        let mut wrapped = vec![0xAAu8; 333];
        wrapped.extend_from_slice(&compressed);
        wrapped.extend_from_slice(&[0xBBu8; 77]);
        let src = write_memfd_file(&wrapped);

        let dest = TempDir::new().unwrap();
        let only_b = extract_zstd_tar_from_fd(
            src.as_file().as_raw_fd(),
            333,
            compressed.len() as u64,
            dest.path().to_string_lossy().into_owned(),
            vec!["b.so".to_owned()],
            20,
            false,
        )
        .unwrap();
        assert_eq!(only_b, vec!["b.so"]);
        assert!(!dest.path().join("a.so").exists());
        assert_eq!(fs::read(dest.path().join("b.so")).unwrap(), b"beta-body");

        let dest_all = TempDir::new().unwrap();
        let all = extract_zstd_tar_from_fd(
            src.as_file().as_raw_fd(),
            333,
            compressed.len() as u64,
            dest_all.path().to_string_lossy().into_owned(),
            vec![],
            20,
            false,
        )
        .unwrap();
        assert_eq!(all, vec!["a.so", "b.so"]);
    }

    #[test]
    fn read_only_extraction_sets_0400_and_allows_atomic_reextract_and_cleanup() {
        let compressed_v1 =
            compress_tar(&build_tar_bytes(&[("liba.so", EntryType::Regular, b"v1")]));
        let src_v1 = write_memfd_file(&compressed_v1);
        let dest = TempDir::new().unwrap();

        let extracted = extract_zstd_tar_from_fd(
            src_v1.as_file().as_raw_fd(),
            0,
            compressed_v1.len() as u64,
            dest.path().to_string_lossy().into_owned(),
            vec![],
            20,
            true,
        )
        .unwrap();
        assert_eq!(extracted, vec!["liba.so"]);
        let lib_path = dest.path().join("liba.so");
        assert_eq!(
            fs::metadata(&lib_path).unwrap().permissions().mode() & 0o777,
            0o400
        );
        assert_eq!(fs::read(&lib_path).unwrap(), b"v1");

        // Re-extracting over an existing 0o400 file succeeds via atomic rename in the writable dir.
        let compressed_v2 = compress_tar(&build_tar_bytes(&[(
            "liba.so",
            EntryType::Regular,
            b"v2-updated",
        )]));
        let src_v2 = write_memfd_file(&compressed_v2);
        extract_zstd_tar_from_fd(
            src_v2.as_file().as_raw_fd(),
            0,
            compressed_v2.len() as u64,
            dest.path().to_string_lossy().into_owned(),
            vec![],
            20,
            true,
        )
        .unwrap();
        assert_eq!(
            fs::metadata(&lib_path).unwrap().permissions().mode() & 0o777,
            0o400
        );
        assert_eq!(fs::read(&lib_path).unwrap(), b"v2-updated");

        fs::remove_dir_all(dest.path()).unwrap();
        assert!(!dest.path().exists());
    }

    #[test]
    fn rejects_traversal_nested_symlink_duplicate_empty_and_corrupt_trailer() {
        type TarEntrySpec<'a> = (&'a str, EntryType, &'a [u8]);
        let cases: &[(&str, &[TarEntrySpec<'_>])] = &[
            ("traversal", &[("../evil.so", EntryType::Regular, b"x")]),
            ("absolute", &[("/etc/passwd", EntryType::Regular, b"x")]),
            ("nested", &[("dir/sub.so", EntryType::Regular, b"x")]),
            ("symlink", &[("link.so", EntryType::Symlink, b"")]),
            ("hardlink", &[("hlink.so", EntryType::Link, b"")]),
            (
                "duplicate",
                &[
                    ("dup.so", EntryType::Regular, b"one"),
                    ("dup.so", EntryType::Regular, b"two"),
                ],
            ),
        ];
        for (label, entries) in cases {
            let compressed = compress_tar(&build_tar_bytes(entries));
            let src = write_memfd_file(&compressed);
            let dest = TempDir::new().unwrap();
            let err = extract_zstd_tar_from_fd(
                src.as_file().as_raw_fd(),
                0,
                compressed.len() as u64,
                dest.path().to_string_lossy().into_owned(),
                vec![],
                20,
                false,
            )
            .expect_err(&format!("case {label} must fail"));
            assert!(
                matches!(err, ZstdTarError::Corrupt { .. }),
                "case {label} gave {err:?}"
            );
        }

        // Empty slice fails cleanly.
        let src = write_memfd_file(&[]);
        let dest = TempDir::new().unwrap();
        assert!(matches!(
            extract_zstd_tar_from_fd(
                src.as_file().as_raw_fd(),
                0,
                0,
                dest.path().to_string_lossy().into_owned(),
                vec![],
                20,
                false,
            ),
            Err(ZstdTarError::Corrupt { .. })
        ));

        // Corrupt trailing bytes after a valid tar frame are caught by trailer drain.
        let mut with_garbage =
            compress_tar(&build_tar_bytes(&[("ok.so", EntryType::Regular, b"ok")]));
        with_garbage.extend_from_slice(b"CORRUPT_TRAILER");
        let src2 = write_memfd_file(&with_garbage);
        let dest2 = TempDir::new().unwrap();
        assert!(matches!(
            extract_zstd_tar_from_fd(
                src2.as_file().as_raw_fd(),
                0,
                with_garbage.len() as u64,
                dest2.path().to_string_lossy().into_owned(),
                vec![],
                20,
                false,
            ),
            Err(ZstdTarError::Corrupt { .. })
        ));
    }
}
