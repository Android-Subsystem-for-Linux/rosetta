//! Per-container model repository scanner and symlink-safe loader.
//!
//! Every traversal under `<modelsDir>/<hex16>/` opens directory hops with `O_DIRECTORY | O_NOFOLLOW`
//! and target files with `O_NOFOLLOW` relative to the parent `dirfd`, enumerating entries through
//! `rustix::fs::RawDir` and checking entry kinds via `statat(AT_SYMLINK_NOFOLLOW)`. Model bytes and
//! any sibling external weight files are copied into host-private storage and container-writable
//! file descriptors are closed immediately so a concurrent guest `ftruncate(0)` cannot trigger
//! `SIGBUS` in the host process.

use std::{
    ffi::CStr,
    fs::{self, File},
    io::{self, Read, Write},
    os::fd::{AsFd, OwnedFd},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use rustix::fs::{AtFlags, FileType, Mode, OFlags, RawDir, openat, statat};
use thiserror::Error;

use crate::proto::{inference::ModelConfig, parse_model_config_pbtxt};

const MAX_CONFIG_PBTXT_BYTES: u64 = 4 * 1024 * 1024;
const MAX_MODEL_FILE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const GETDENTS_BUF_BYTES: usize = 8192;

static STAGING_NONCE: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Error)]
pub enum RepoError {
    #[error("invalid model name {name:?}: {reason}")]
    InvalidName { name: String, reason: &'static str },
    #[error("model {model:?} not found: {detail}")]
    NotFound { model: String, detail: String },
    #[error("invalid model config for {model:?}: {detail}")]
    InvalidConfig { model: String, detail: String },
    #[error("unsafe path in model repository for {model:?}: {detail}")]
    UnsafePath { model: String, detail: String },
    #[error("repository I/O error: {0}")]
    Io(#[from] io::Error),
}

/// Summary of one model entry discovered on disk under `<modelsDir>/<hex16>/`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoModelEntry {
    pub name: String,
    pub latest_version: Option<String>,
}

/// Private host copy of a model ready to hand to ONNX Runtime without holding any
/// container-writable file descriptor open.
pub enum StagedModelPayload {
    /// Single-file ONNX model held in private host RAM (zero staging disk files).
    InMemory(Vec<u8>),
    /// Model with sibling external weight files staged in a host-private directory that is
    /// automatically removed on drop once ORT finishes compiling the session.
    StagedDir { dir: PathBuf, model_file: PathBuf },
}

impl Drop for StagedModelPayload {
    fn drop(&mut self) {
        if let Self::StagedDir { dir, .. } = self {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

/// Validated model version + optional `config.pbtxt` + private host payload.
pub struct StagedModel {
    pub name: String,
    pub version: String,
    pub config: Option<ModelConfig>,
    pub payload: StagedModelPayload,
}

/// Validates a strict single-segment Triton model name.
pub fn validate_model_name(name: &str) -> Result<(), RepoError> {
    if name.is_empty() {
        return Err(RepoError::InvalidName {
            name: name.to_owned(),
            reason: "must not be empty",
        });
    }
    if name == "." || name == ".." {
        return Err(RepoError::InvalidName {
            name: name.to_owned(),
            reason: "must not be '.' or '..'",
        });
    }
    if name.contains(['/', '\\', '\0']) {
        return Err(RepoError::InvalidName {
            name: name.to_owned(),
            reason: "must not contain '/', '\\', or NUL",
        });
    }
    Ok(())
}

/// Lists models present in `<models_root>` together with each model's highest numeric version.
pub fn scan_repository(models_root: &Path) -> Result<Vec<RepoModelEntry>, RepoError> {
    let root_fd = match open_dir_nofollow(None, models_root, "<repo>") {
        Ok(fd) => fd,
        Err(RepoError::NotFound { .. }) => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    let mut entries = Vec::new();
    for name in read_dir_utf8_names(&root_fd, "<repo>")? {
        if validate_model_name(&name).is_err() {
            continue;
        }
        let Ok(model_fd) = open_dir_nofollow(Some(&root_fd), Path::new(&name), &name) else {
            continue;
        };
        let latest_version = find_latest_version(&model_fd, &name)?.map(|(_, raw_name)| raw_name);
        entries.push(RepoModelEntry {
            name,
            latest_version,
        });
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(entries)
}

/// Safely resolves and copies a model version from `models_root` into host-private memory or
/// `staging_root`, closing all container-writable file descriptors before returning.
pub fn stage_model_from_repo(
    models_root: &Path,
    staging_root: &Path,
    container_key: &str,
    model_name: &str,
) -> Result<StagedModel, RepoError> {
    validate_model_name(model_name)?;

    let root_fd = open_dir_nofollow(None, models_root, model_name)?;
    let model_fd = open_dir_nofollow(Some(&root_fd), Path::new(model_name), model_name)?;

    let config = read_optional_config(&model_fd, model_name)?;

    let (_, version) =
        find_latest_version(&model_fd, model_name)?.ok_or_else(|| RepoError::NotFound {
            model: model_name.to_owned(),
            detail: "no numeric version subdirectory found".to_owned(),
        })?;

    let version_fd = open_dir_nofollow(Some(&model_fd), Path::new(&version), model_name)?;

    let model_filename = config
        .as_ref()
        .map(|c| c.default_model_filename.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("model.onnx");
    validate_model_name(model_filename)?;

    let sibling_files = collect_sibling_files(&version_fd, model_filename, model_name)?;
    let mut model_file = open_regular_nofollow(&version_fd, Path::new(model_filename), model_name)?;

    let payload = if sibling_files.is_empty() {
        let bytes = read_bounded_file(&mut model_file, MAX_MODEL_FILE_BYTES, model_name)?;
        drop(model_file);
        StagedModelPayload::InMemory(bytes)
    } else {
        stage_into_dir(
            &version_fd,
            staging_root,
            container_key,
            model_name,
            &version,
            model_filename,
            model_file,
            &sibling_files,
        )?
    };

    Ok(StagedModel {
        name: model_name.to_owned(),
        version,
        config,
        payload,
    })
}

fn read_dir_utf8_names(dir_fd: &OwnedFd, model_name: &str) -> Result<Vec<String>, RepoError> {
    let mut buf = Vec::with_capacity(GETDENTS_BUF_BYTES);
    let mut iter = RawDir::new(dir_fd.as_fd(), buf.spare_capacity_mut());
    let mut names = Vec::new();
    while let Some(entry) = iter.next() {
        let entry = entry.map_err(|err| RepoError::Io(io::Error::from(err)))?;
        let raw_name: &CStr = entry.file_name();
        if matches!(raw_name.to_bytes(), b"." | b"..") {
            continue;
        }
        let name = raw_name.to_str().map_err(|_| RepoError::UnsafePath {
            model: model_name.to_owned(),
            detail: "non-UTF-8 entry in repository directory".to_owned(),
        })?;
        names.push(name.to_owned());
    }
    Ok(names)
}

fn stat_entry_nofollow(dir_fd: &OwnedFd, name: &str) -> Result<FileType, RepoError> {
    let st = statat(dir_fd.as_fd(), name, AtFlags::SYMLINK_NOFOLLOW)
        .map_err(|err| RepoError::Io(io::Error::from(err)))?;
    Ok(FileType::from_raw_mode(st.st_mode))
}

fn collect_sibling_files(
    version_fd: &OwnedFd,
    model_filename: &str,
    model_name: &str,
) -> Result<Vec<String>, RepoError> {
    let mut sibling_files = Vec::new();
    for file_name in read_dir_utf8_names(version_fd, model_name)? {
        if file_name == model_filename {
            continue;
        }
        let file_type = stat_entry_nofollow(version_fd, &file_name)?;
        if file_type.is_symlink() {
            return Err(RepoError::UnsafePath {
                model: model_name.to_owned(),
                detail: format!("symlink {file_name:?} rejected inside model version directory"),
            });
        }
        if file_type.is_file() {
            sibling_files.push(file_name);
        }
    }
    Ok(sibling_files)
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal staging helper passes already-validated dirfds and names without extra wrapper struct"
)]
fn stage_into_dir(
    version_fd: &OwnedFd,
    staging_root: &Path,
    container_key: &str,
    model_name: &str,
    version: &str,
    model_filename: &str,
    mut model_file: File,
    sibling_files: &[String],
) -> Result<StagedModelPayload, RepoError> {
    let nonce = STAGING_NONCE.fetch_add(1, Ordering::Relaxed);
    let stage_dir = staging_root
        .join(container_key)
        .join(format!("{model_name}-{version}-{nonce}"));
    fs::create_dir_all(&stage_dir)?;
    let staged_model_path = stage_dir.join(model_filename);

    let copy_result = (|| -> Result<(), RepoError> {
        copy_bounded_file(
            &mut model_file,
            &staged_model_path,
            MAX_MODEL_FILE_BYTES,
            model_name,
        )?;
        drop(model_file);
        for sibling in sibling_files {
            validate_model_name(sibling)?;
            let mut sib_file = open_regular_nofollow(version_fd, Path::new(sibling), model_name)?;
            copy_bounded_file(
                &mut sib_file,
                &stage_dir.join(sibling),
                MAX_MODEL_FILE_BYTES,
                model_name,
            )?;
        }
        Ok(())
    })();

    if let Err(err) = copy_result {
        let _ = fs::remove_dir_all(&stage_dir);
        return Err(err);
    }
    Ok(StagedModelPayload::StagedDir {
        dir: stage_dir,
        model_file: staged_model_path,
    })
}

fn read_optional_config(
    model_fd: &OwnedFd,
    model_name: &str,
) -> Result<Option<ModelConfig>, RepoError> {
    match open_regular_nofollow(model_fd, Path::new("config.pbtxt"), model_name) {
        Ok(mut file) => {
            let bytes = read_bounded_file(&mut file, MAX_CONFIG_PBTXT_BYTES, model_name)?;
            let text = String::from_utf8(bytes).map_err(|err| RepoError::InvalidConfig {
                model: model_name.to_owned(),
                detail: format!("config.pbtxt is not valid UTF-8: {err}"),
            })?;
            let cfg =
                parse_model_config_pbtxt(&text).map_err(|detail| RepoError::InvalidConfig {
                    model: model_name.to_owned(),
                    detail,
                })?;
            Ok(Some(cfg))
        }
        Err(RepoError::NotFound { .. }) => Ok(None),
        Err(err) => Err(err),
    }
}

fn find_latest_version(
    model_fd: &OwnedFd,
    model_name: &str,
) -> Result<Option<(u64, String)>, RepoError> {
    let mut best: Option<(u64, String)> = None;
    for name in read_dir_utf8_names(model_fd, model_name)? {
        let Ok(num) = name.parse::<u64>() else {
            continue;
        };
        if num == 0 {
            continue;
        }
        let file_type = stat_entry_nofollow(model_fd, &name)?;
        if file_type.is_symlink() {
            return Err(RepoError::UnsafePath {
                model: model_name.to_owned(),
                detail: format!("version {name:?} must not be a symlink"),
            });
        }
        if file_type.is_dir() && best.as_ref().is_none_or(|(prev, _)| num > *prev) {
            best = Some((num, name));
        }
    }
    Ok(best)
}

fn open_dir_nofollow(
    parent: Option<&OwnedFd>,
    path: &Path,
    model_name: &str,
) -> Result<OwnedFd, RepoError> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let res = match parent {
        Some(dirfd) => openat(dirfd.as_fd(), path, flags, Mode::empty()),
        None => openat(rustix::fs::CWD, path, flags, Mode::empty()),
    };
    res.map_err(|err| map_open_errno(err, path, model_name))
}

fn open_regular_nofollow(
    parent: &OwnedFd,
    rel: &Path,
    model_name: &str,
) -> Result<File, RepoError> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = openat(parent.as_fd(), rel, flags, Mode::empty())
        .map_err(|err| map_open_errno(err, rel, model_name))?;
    let file = File::from(fd);
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(RepoError::UnsafePath {
            model: model_name.to_owned(),
            detail: format!("{} is not a regular file", rel.display()),
        });
    }
    Ok(file)
}

fn map_open_errno(err: rustix::io::Errno, path: &Path, model_name: &str) -> RepoError {
    if err == rustix::io::Errno::NOENT {
        RepoError::NotFound {
            model: model_name.to_owned(),
            detail: format!("missing {}", path.display()),
        }
    } else if err == rustix::io::Errno::LOOP || err == rustix::io::Errno::NOTDIR {
        RepoError::UnsafePath {
            model: model_name.to_owned(),
            detail: format!("rejected {} ({err})", path.display()),
        }
    } else {
        RepoError::Io(io::Error::from(err))
    }
}

fn read_bounded_file(file: &mut File, limit: u64, model_name: &str) -> Result<Vec<u8>, RepoError> {
    let len = file.metadata()?.len();
    if len > limit {
        return Err(RepoError::InvalidConfig {
            model: model_name.to_owned(),
            detail: format!("file size {len} exceeds limit {limit}"),
        });
    }
    let mut buf = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
    file.take(limit.saturating_add(1)).read_to_end(&mut buf)?;
    if buf.len() as u64 > limit {
        return Err(RepoError::InvalidConfig {
            model: model_name.to_owned(),
            detail: format!("file grew past limit {limit} while reading"),
        });
    }
    Ok(buf)
}

fn copy_bounded_file(
    src: &mut File,
    dst_path: &Path,
    limit: u64,
    model_name: &str,
) -> Result<(), RepoError> {
    let mut dst = File::create(dst_path)?;
    let mut copied: u64 = 0;
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let n = src.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        copied = copied.saturating_add(n as u64);
        if copied > limit {
            return Err(RepoError::InvalidConfig {
                model: model_name.to_owned(),
                detail: format!("file exceeded limit {limit} during staging copy"),
            });
        }
        dst.write_all(&chunk[..n])?;
    }
    dst.flush()?;
    Ok(())
}
