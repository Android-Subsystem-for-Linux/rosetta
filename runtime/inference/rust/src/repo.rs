//! Per-container model repository scanner and symlink-safe loader.
//!
//! Every traversal under `<modelsDir>/<hex16>/` opens directory hops with `O_DIRECTORY | O_NOFOLLOW`
//! and target files with `O_NOFOLLOW`, verifying canonical containment inside the container's
//! isolated repository root. Model bytes and any sibling external weight files are copied into
//! host-private storage and container-writable file descriptors are closed immediately so a
//! concurrent guest `ftruncate(0)` cannot trigger `SIGBUS` in the host process.

use std::{
    fs::{self, File},
    io::{self, Read, Write},
    os::fd::{AsFd, OwnedFd},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use rustix::fs::{Mode, OFlags, openat};
use thiserror::Error;

use crate::proto::{inference::ModelConfig, parse_model_config_pbtxt};

const MAX_CONFIG_PBTXT_BYTES: u64 = 4 * 1024 * 1024;
const MAX_MODEL_FILE_BYTES: u64 = 4 * 1024 * 1024 * 1024;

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
    if !models_root.exists() {
        return Ok(Vec::new());
    }
    let root_fd = open_dir_nofollow(None, models_root, "<repo>")?;
    let mut entries = Vec::new();
    for entry in fs::read_dir(models_root)? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if validate_model_name(&name).is_err() {
            continue;
        }
        let Ok(model_fd) = open_dir_nofollow(Some(&root_fd), Path::new(&name), &name) else {
            continue;
        };
        drop(model_fd);
        let model_dir = models_root.join(&name);
        let latest_version = find_latest_version(&model_dir, &name)?.map(|(_, raw_name)| raw_name);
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

    let canonical_root = fs::canonicalize(models_root).map_err(|err| RepoError::NotFound {
        model: model_name.to_owned(),
        detail: format!("repository root unavailable: {err}"),
    })?;

    let root_fd = open_dir_nofollow(None, &canonical_root, model_name)?;
    let model_fd = open_dir_nofollow(Some(&root_fd), Path::new(model_name), model_name)?;
    let model_dir = canonical_root.join(model_name);
    verify_contained(&canonical_root, &model_dir, model_name)?;

    let config = read_optional_config(&model_fd, &canonical_root, &model_dir, model_name)?;

    let (_, version) =
        find_latest_version(&model_dir, model_name)?.ok_or_else(|| RepoError::NotFound {
            model: model_name.to_owned(),
            detail: "no numeric version subdirectory found".to_owned(),
        })?;

    let version_fd = open_dir_nofollow(Some(&model_fd), Path::new(&version), model_name)?;
    let version_dir = model_dir.join(&version);
    verify_contained(&canonical_root, &version_dir, model_name)?;

    let model_filename = config
        .as_ref()
        .map(|c| c.default_model_filename.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("model.onnx");
    validate_model_name(model_filename)?;

    let sibling_files = collect_sibling_files(&version_dir, model_filename, model_name)?;
    let model_path = version_dir.join(model_filename);
    let mut model_file = open_regular_nofollow(&version_fd, Path::new(model_filename), model_name)?;
    verify_contained(&canonical_root, &model_path, model_name)?;

    let payload = if sibling_files.is_empty() {
        let bytes = read_bounded_file(&mut model_file, MAX_MODEL_FILE_BYTES, model_name)?;
        drop(model_file);
        StagedModelPayload::InMemory(bytes)
    } else {
        stage_into_dir(
            &canonical_root,
            &version_fd,
            &version_dir,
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

fn collect_sibling_files(
    version_dir: &Path,
    model_filename: &str,
    model_name: &str,
) -> Result<Vec<String>, RepoError> {
    let mut sibling_files = Vec::new();
    for entry in fs::read_dir(version_dir)? {
        let entry = entry?;
        let Ok(file_name) = entry.file_name().into_string() else {
            return Err(RepoError::UnsafePath {
                model: model_name.to_owned(),
                detail: "non-UTF-8 entry in version directory".to_owned(),
            });
        };
        if file_name == model_filename {
            continue;
        }
        let meta = fs::symlink_metadata(entry.path())?;
        if meta.file_type().is_symlink() {
            return Err(RepoError::UnsafePath {
                model: model_name.to_owned(),
                detail: format!("symlink {file_name:?} rejected inside model version directory"),
            });
        }
        if meta.file_type().is_file() {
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
    canonical_root: &Path,
    version_fd: &OwnedFd,
    version_dir: &Path,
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
            let sib_path = version_dir.join(sibling);
            let mut sib_file = open_regular_nofollow(version_fd, Path::new(sibling), model_name)?;
            verify_contained(canonical_root, &sib_path, model_name)?;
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
    canonical_root: &Path,
    model_dir: &Path,
    model_name: &str,
) -> Result<Option<ModelConfig>, RepoError> {
    let config_name = Path::new("config.pbtxt");
    match open_regular_nofollow(model_fd, config_name, model_name) {
        Ok(mut file) => {
            verify_contained(canonical_root, &model_dir.join(config_name), model_name)?;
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
    model_dir: &Path,
    model_name: &str,
) -> Result<Option<(u64, String)>, RepoError> {
    let mut best: Option<(u64, String)> = None;
    for entry in fs::read_dir(model_dir)? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Ok(num) = name.parse::<u64>() else {
            continue;
        };
        if num == 0 {
            continue;
        }
        let meta = fs::symlink_metadata(entry.path())?;
        if meta.file_type().is_symlink() {
            return Err(RepoError::UnsafePath {
                model: model_name.to_owned(),
                detail: format!("version {name:?} must not be a symlink"),
            });
        }
        if meta.file_type().is_dir() && best.as_ref().is_none_or(|(prev, _)| num > *prev) {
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

fn verify_contained(
    canonical_root: &Path,
    target: &Path,
    model_name: &str,
) -> Result<(), RepoError> {
    let canonical = fs::canonicalize(target).map_err(|err| RepoError::UnsafePath {
        model: model_name.to_owned(),
        detail: format!("canonicalize {} failed: {err}", target.display()),
    })?;
    if !canonical.starts_with(canonical_root) {
        return Err(RepoError::UnsafePath {
            model: model_name.to_owned(),
            detail: format!("{} escapes repository root", canonical.display()),
        });
    }
    Ok(())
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
