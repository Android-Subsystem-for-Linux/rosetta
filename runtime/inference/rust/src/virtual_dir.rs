//! Vendor-neutral read-only virtual directory backed by a `ZIP_STORED` `.tar.zst` archive slice.
//!
//! Serves `stat`/`access` zero-decompression directly from a build-time manifest and streams a
//! single whitelisted tar entry into a read-only sealed `memfd` on `open`/`fopen`, keeping peak
//! memory bounded to the active entry and avoiding any disk extraction.

use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    os::fd::{AsFd, OwnedFd},
    path::{Component, Path},
    sync::{
        Arc, Mutex, OnceLock, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use asl_bhook::{AccessDecision, HookHandle, OpenDecision, PosixFileInterceptor, StatDecision};
use asl_foundation::sync::{MutexUnpoisonExt, RwLockUnpoisonExt};
use asl_zstd::StreamReader;
use rustix::io::{Errno, pread};
use tar::Archive;

const MAX_ALLOWED_WINDOW_LOG: u32 = 27;
const MIN_ALLOWED_WINDOW_LOG: u32 = 10;
const STREAM_COPY_BUF_BYTES: usize = 64 * 1024;
const VIRTUAL_DIR_MODE: u32 = 0o040_555;
const VIRTUAL_FILE_MODE: u32 = 0o100_444;

/// Single whitelisted regular file inside a [`VirtualTarZstMountSpec`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VirtualDirEntry {
    pub name: String,
    pub uncompressed_size: u64,
}

/// Configuration for mounting a read-only `.tar.zst` slice at `mount_prefix`.
pub struct VirtualTarZstMountSpec {
    pub mount_prefix: String,
    pub archive_fd: OwnedFd,
    pub archive_offset: u64,
    pub archive_length: u64,
    pub zstd_window_log_max: u32,
    pub caller_lib_prefixes: Vec<String>,
    pub entries: Vec<VirtualDirEntry>,
}

struct EntryMeta {
    size: u64,
    ino: u64,
    stat_logged: AtomicBool,
}

struct MountedDir {
    id: u64,
    mount_prefix: String,
    dir_ino: u64,
    archive_fd: Arc<OwnedFd>,
    archive_offset: u64,
    archive_end: u64,
    zstd_window_log_max: u32,
    entries: HashMap<String, EntryMeta>,
}

struct HookLedger {
    mount_prefixes: HashMap<u64, Vec<String>>,
    prefix_hooks: HashMap<String, (usize, HookHandle)>,
}

impl HookLedger {
    fn new() -> Self {
        Self {
            mount_prefixes: HashMap::new(),
            prefix_hooks: HashMap::new(),
        }
    }

    fn acquire(&mut self, mount_id: u64, prefixes: Vec<String>) -> Result<(), String> {
        let mut newly_installed = Vec::new();
        let mut incremented = Vec::new();
        for prefix in &prefixes {
            if let Some((count, _)) = self.prefix_hooks.get_mut(prefix) {
                *count += 1;
                incremented.push(prefix.clone());
                continue;
            }
            match asl_bhook::hook_partial_posix_io(std::slice::from_ref(prefix)) {
                Ok(handle) => {
                    self.prefix_hooks.insert(prefix.clone(), (1, handle));
                    newly_installed.push(prefix.clone());
                }
                Err(err) => {
                    for added in newly_installed {
                        self.prefix_hooks.remove(&added);
                    }
                    for inc in incremented {
                        if let Some((count, _)) = self.prefix_hooks.get_mut(&inc) {
                            *count -= 1;
                        }
                    }
                    return Err(err);
                }
            }
        }
        self.mount_prefixes.insert(mount_id, prefixes);
        Ok(())
    }

    fn release(&mut self, mount_id: u64) {
        let Some(prefixes) = self.mount_prefixes.remove(&mount_id) else {
            return;
        };
        for prefix in prefixes {
            let remove = if let Some((count, _)) = self.prefix_hooks.get_mut(&prefix) {
                *count = count.saturating_sub(1);
                *count == 0
            } else {
                false
            };
            if remove {
                self.prefix_hooks.remove(&prefix);
            }
        }
    }

    fn release_all(&mut self) {
        self.mount_prefixes.clear();
        self.prefix_hooks.clear();
    }
}

/// Thread-safe registry of mounted `.tar.zst` virtual directories.
///
/// Lookups hold a shared read lock only while resolving the mount and manifest entry; all Zstd
/// streaming decompression and `memfd` creation execute lock-free outside the `RwLock`.
pub struct VirtualDirTable {
    next_id: AtomicU64,
    mounts: RwLock<Vec<Arc<MountedDir>>>,
    hooks: Mutex<HookLedger>,
    install_hooks: bool,
}

impl VirtualDirTable {
    pub fn new(install_hooks: bool) -> Self {
        Self {
            next_id: AtomicU64::new(1),
            mounts: RwLock::new(Vec::new()),
            hooks: Mutex::new(HookLedger::new()),
            install_hooks,
        }
    }

    /// Validates `spec`, registers the virtual directory, and (when `install_hooks` is enabled)
    /// installs partial ByteHook POSIX file-I/O hooks for `spec.caller_lib_prefixes`.
    pub fn mount(&self, spec: VirtualTarZstMountSpec) -> Result<u64, String> {
        let mount_prefix = normalize_mount_prefix(&spec.mount_prefix)?;
        if spec.archive_length == 0 {
            return Err(format!(
                "archive_length must be > 0 for mount {mount_prefix}"
            ));
        }
        let archive_end = spec
            .archive_offset
            .checked_add(spec.archive_length)
            .ok_or_else(|| {
                format!(
                    "archive slice overflow for {mount_prefix}: offset={}, length={}",
                    spec.archive_offset, spec.archive_length
                )
            })?;
        if archive_end > i64::MAX as u64 {
            return Err(format!(
                "archive slice end {archive_end} exceeds off_t range for {mount_prefix}"
            ));
        }
        if !(MIN_ALLOWED_WINDOW_LOG..=MAX_ALLOWED_WINDOW_LOG).contains(&spec.zstd_window_log_max) {
            return Err(format!(
                "zstd_window_log_max {} out of range {MIN_ALLOWED_WINDOW_LOG}..={MAX_ALLOWED_WINDOW_LOG}",
                spec.zstd_window_log_max
            ));
        }
        let caller_prefixes = normalize_caller_prefixes(&spec.caller_lib_prefixes)?;
        if spec.entries.is_empty() {
            return Err(format!("entries must not be empty for {mount_prefix}"));
        }

        let mount_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let dir_ino = (mount_id << 32) | 1;
        let mut entries = HashMap::with_capacity(spec.entries.len());
        for (idx, entry) in spec.entries.into_iter().enumerate() {
            validate_entry_name(&entry.name)?;
            let ino = (mount_id << 32) | (idx as u64 + 2);
            if entries
                .insert(
                    entry.name.clone(),
                    EntryMeta {
                        size: entry.uncompressed_size,
                        ino,
                        stat_logged: AtomicBool::new(false),
                    },
                )
                .is_some()
            {
                return Err(format!(
                    "duplicate virtual dir entry {:?} for {mount_prefix}",
                    entry.name
                ));
            }
        }

        let entry_count = entries.len();
        let mounted = Arc::new(MountedDir {
            id: mount_id,
            mount_prefix: mount_prefix.clone(),
            dir_ino,
            archive_fd: Arc::new(spec.archive_fd),
            archive_offset: spec.archive_offset,
            archive_end,
            zstd_window_log_max: spec.zstd_window_log_max,
            entries,
        });

        let mut hooks_guard = self.hooks.lock_unpoison();
        {
            let mounts_guard = self.mounts.read_unpoison();
            for existing in mounts_guard.iter() {
                if prefixes_overlap(&existing.mount_prefix, &mount_prefix) {
                    return Err(format!(
                        "mount prefix {mount_prefix:?} overlaps existing mount {:?}",
                        existing.mount_prefix
                    ));
                }
            }
        }
        if self.install_hooks {
            hooks_guard.acquire(mount_id, caller_prefixes.clone())?;
        }
        self.mounts.write_unpoison().push(mounted);

        log::info!(
            "ByteHook virtual_dir mounted: id={mount_id} prefix={mount_prefix} entries={entry_count} \
             slice=[{}..{}) wlog={} callers={caller_prefixes:?}",
            spec.archive_offset,
            archive_end,
            spec.zstd_window_log_max,
        );
        Ok(mount_id)
    }

    pub fn unmount(&self, mount_id: u64) {
        let mut hooks_guard = self.hooks.lock_unpoison();
        let mut removed_prefix = None;
        {
            let mut mounts_guard = self.mounts.write_unpoison();
            if let Some(pos) = mounts_guard.iter().position(|m| m.id == mount_id) {
                removed_prefix = Some(mounts_guard.remove(pos).mount_prefix.clone());
            }
        }
        if self.install_hooks {
            hooks_guard.release(mount_id);
        }
        if let Some(prefix) = removed_prefix {
            log::info!("ByteHook virtual_dir unmounted: id={mount_id} prefix={prefix}");
        }
    }

    pub fn unmount_all(&self) {
        let mut hooks_guard = self.hooks.lock_unpoison();
        let count = {
            let mut mounts_guard = self.mounts.write_unpoison();
            let len = mounts_guard.len();
            mounts_guard.clear();
            len
        };
        if self.install_hooks {
            hooks_guard.release_all();
        }
        if count > 0 {
            log::info!("ByteHook virtual_dir unmounted all ({count} mount(s))");
        }
    }

    pub fn mount_count(&self) -> usize {
        self.mounts.read_unpoison().len()
    }
}

impl PosixFileInterceptor for VirtualDirTable {
    fn on_open(
        &self,
        path: &str,
        readonly: bool,
        cloexec: bool,
        require_dir: bool,
    ) -> OpenDecision {
        let target = {
            let mounts = self.mounts.read_unpoison();
            let mut matched = None;
            for mount in mounts.iter() {
                if let Some(kind) = match_mount_path(&mount.mount_prefix, path) {
                    matched = Some((Arc::clone(mount), kind));
                    break;
                }
            }
            let Some((mount, kind)) = matched else {
                return OpenDecision::PassThrough;
            };
            match kind {
                PathMatch::Directory => return OpenDecision::Err(libc::EISDIR),
                PathMatch::Missing => {
                    return OpenDecision::Err(if readonly { libc::ENOENT } else { libc::EROFS });
                }
                PathMatch::Entry(name) => {
                    if !readonly {
                        return OpenDecision::Err(libc::EROFS);
                    }
                    let Some(meta) = mount.entries.get(name) else {
                        return OpenDecision::Err(libc::ENOENT);
                    };
                    if require_dir {
                        return OpenDecision::Err(libc::ENOTDIR);
                    }
                    let expected_size = meta.size;
                    (mount, name.to_owned(), expected_size)
                }
            }
        };

        let (mount, entry_name, expected_size) = target;
        match extract_entry_to_memfd(&mount, &entry_name, expected_size, cloexec) {
            Ok(fd) => {
                log::info!(
                    "ByteHook virtual_dir hit: open {path} -> memfd ({expected_size} B, cloexec={cloexec})"
                );
                OpenDecision::Fd(fd)
            }
            Err((errno, detail)) => {
                log::warn!("ByteHook virtual_dir open failed for {path} (errno={errno}): {detail}");
                OpenDecision::Err(errno)
            }
        }
    }

    fn on_stat(&self, path: &str) -> StatDecision {
        let mounts = self.mounts.read_unpoison();
        for mount in mounts.iter() {
            let Some(kind) = match_mount_path(&mount.mount_prefix, path) else {
                continue;
            };
            return match kind {
                PathMatch::Directory => StatDecision::Entry {
                    mode: VIRTUAL_DIR_MODE,
                    size: 0,
                    ino: mount.dir_ino,
                },
                PathMatch::Missing => StatDecision::Err(libc::ENOENT),
                PathMatch::Entry(name) => match mount.entries.get(name) {
                    Some(meta) => {
                        if !meta.stat_logged.swap(true, Ordering::Relaxed) {
                            log::info!(
                                "ByteHook virtual_dir hit: stat {path} (size={} B, zero-decompress)",
                                meta.size
                            );
                        }
                        StatDecision::Entry {
                            mode: VIRTUAL_FILE_MODE,
                            size: meta.size,
                            ino: meta.ino,
                        }
                    }
                    None => StatDecision::Err(libc::ENOENT),
                },
            };
        }
        StatDecision::PassThrough
    }

    fn on_access(&self, path: &str, mode: i32) -> AccessDecision {
        const VALID_MASK: i32 = libc::F_OK | libc::R_OK | libc::W_OK | libc::X_OK;
        let mounts = self.mounts.read_unpoison();
        for mount in mounts.iter() {
            let Some(kind) = match_mount_path(&mount.mount_prefix, path) else {
                continue;
            };
            if (mode & !VALID_MASK) != 0 {
                return AccessDecision::Err(libc::EINVAL);
            }
            return match kind {
                PathMatch::Directory => {
                    if (mode & libc::W_OK) != 0 {
                        AccessDecision::Err(libc::EACCES)
                    } else {
                        AccessDecision::Ok
                    }
                }
                PathMatch::Missing => AccessDecision::Err(libc::ENOENT),
                PathMatch::Entry(name) => match mount.entries.get(name) {
                    Some(_) => {
                        if (mode & (libc::W_OK | libc::X_OK)) != 0 {
                            AccessDecision::Err(libc::EACCES)
                        } else {
                            AccessDecision::Ok
                        }
                    }
                    None => AccessDecision::Err(libc::ENOENT),
                },
            };
        }
        AccessDecision::PassThrough
    }
}

static GLOBAL_TABLE: OnceLock<Arc<VirtualDirTable>> = OnceLock::new();

fn global_table() -> &'static Arc<VirtualDirTable> {
    GLOBAL_TABLE.get_or_init(|| {
        let table = Arc::new(VirtualDirTable::new(true));
        asl_bhook::set_interceptor(Arc::clone(&table) as Arc<dyn PosixFileInterceptor>);
        table
    })
}

/// Mounts a virtual `.tar.zst` directory in the process-wide ByteHook registry.
pub fn mount_global(spec: VirtualTarZstMountSpec) -> Result<u64, String> {
    global_table().mount(spec)
}

/// Unmounts a single virtual directory by ID from the process-wide registry.
pub fn unmount_global(mount_id: u64) {
    if let Some(table) = GLOBAL_TABLE.get() {
        table.unmount(mount_id);
    }
}

/// Unmounts all active virtual directories, unhooking ByteHook stubs and closing archive FDs.
pub fn unmount_all_global() {
    if let Some(table) = GLOBAL_TABLE.get() {
        table.unmount_all();
    }
}

#[derive(Debug, PartialEq, Eq)]
enum PathMatch<'a> {
    Directory,
    Entry(&'a str),
    Missing,
}

fn match_mount_path<'a>(mount_prefix: &str, path: &'a str) -> Option<PathMatch<'a>> {
    let rest = path.strip_prefix(mount_prefix)?;
    if rest.is_empty() {
        return Some(PathMatch::Directory);
    }
    let after_slash = rest.strip_prefix('/')?;
    let trimmed = after_slash.trim_start_matches('/');
    if trimmed.is_empty() {
        return Some(PathMatch::Directory);
    }
    if trimmed.contains('/') || trimmed == "." || trimmed == ".." {
        return Some(PathMatch::Missing);
    }
    Some(PathMatch::Entry(trimmed))
}

fn normalize_mount_prefix(raw: &str) -> Result<String, String> {
    if !raw.starts_with('/') || raw.contains('\0') {
        return Err(format!(
            "mount_prefix must be an absolute path without NUL: {raw:?}"
        ));
    }
    let trimmed = raw.trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("mount_prefix must not be root '/'".to_owned());
    }
    for segment in trimmed[1..].split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(format!("invalid mount_prefix segment in {raw:?}"));
        }
    }
    Ok(trimmed.to_owned())
}

fn prefixes_overlap(a: &str, b: &str) -> bool {
    a == b
        || a.strip_prefix(b).is_some_and(|r| r.starts_with('/'))
        || b.strip_prefix(a).is_some_and(|r| r.starts_with('/'))
}

fn normalize_caller_prefixes(raw: &[String]) -> Result<Vec<String>, String> {
    if raw.is_empty() {
        return Err("caller_lib_prefixes must not be empty".to_owned());
    }
    let mut seen = HashSet::with_capacity(raw.len());
    let mut out = Vec::with_capacity(raw.len());
    for prefix in raw {
        if prefix.is_empty() || prefix.contains(['/', '\0']) {
            return Err(format!("invalid caller library prefix: {prefix:?}"));
        }
        if seen.insert(prefix.clone()) {
            out.push(prefix.clone());
        }
    }
    Ok(out)
}

fn validate_entry_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.len() > 240
        || name.contains(['/', '\\', '\0'])
    {
        return Err(format!("invalid virtual dir entry name: {name:?}"));
    }
    Ok(())
}

fn extract_tar_basename(path: &Path) -> Option<String> {
    let mut normal_name: Option<&str> = None;
    for comp in path.components() {
        match comp {
            Component::CurDir => continue,
            Component::Normal(seg) if normal_name.is_none() => {
                let text = seg.to_str()?;
                if validate_entry_name(text).is_err() {
                    return None;
                }
                normal_name = Some(text);
            }
            _ => return None,
        }
    }
    normal_name.map(str::to_owned)
}

/// Stateless `pread`-backed bounded slice reader over a shared `Arc<OwnedFd>`.
struct FdSliceReader {
    fd: Arc<OwnedFd>,
    pos: u64,
    end: u64,
}

impl FdSliceReader {
    fn new(fd: Arc<OwnedFd>, start_offset: u64, end_offset: u64) -> Self {
        Self {
            fd,
            pos: start_offset,
            end: end_offset,
        }
    }
}

impl Read for FdSliceReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let remaining = self.end.saturating_sub(self.pos);
        if remaining == 0 || buf.is_empty() {
            return Ok(0);
        }
        let limit = usize::try_from(remaining)
            .unwrap_or(usize::MAX)
            .min(buf.len());
        loop {
            match pread(self.fd.as_fd(), &mut buf[..limit], self.pos) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        format!("unexpected EOF reading archive fd at offset {}", self.pos),
                    ));
                }
                Ok(n) => {
                    self.pos += n as u64;
                    return Ok(n);
                }
                Err(Errno::INTR) => continue,
                Err(err) => return Err(io::Error::from_raw_os_error(err.raw_os_error())),
            }
        }
    }
}

fn extract_entry_to_memfd(
    mount: &MountedDir,
    target_name: &str,
    expected_size: u64,
    cloexec: bool,
) -> Result<OwnedFd, (i32, String)> {
    let slice = FdSliceReader::new(
        Arc::clone(&mount.archive_fd),
        mount.archive_offset,
        mount.archive_end,
    );
    let stream = StreamReader::new(slice, mount.zstd_window_log_max).map_err(|err| {
        (
            libc::EIO,
            format!("init zstd stream for {target_name}: {err}"),
        )
    })?;
    let mut archive = Archive::new(stream);
    let entries = archive.entries().map_err(|err| {
        (
            libc::EIO,
            format!("read tar entries for {target_name}: {err}"),
        )
    })?;

    for entry_res in entries {
        let mut entry = entry_res.map_err(|err| {
            (
                libc::EIO,
                format!("read tar header for {target_name}: {err}"),
            )
        })?;
        let entry_type = entry.header().entry_type();
        if entry_type.is_dir() || !entry_type.is_file() {
            continue;
        }
        let raw_path = entry.path().map_err(|err| {
            (
                libc::EIO,
                format!("decode tar path for {target_name}: {err}"),
            )
        })?;
        if extract_tar_basename(&raw_path).as_deref() != Some(target_name) {
            continue;
        }

        let header_size = entry
            .header()
            .size()
            .map_err(|err| (libc::EIO, format!("read tar size for {target_name}: {err}")))?;
        if header_size != expected_size {
            return Err((
                libc::EIO,
                format!(
                    "tar entry {target_name} header size {header_size} != manifest size {expected_size}"
                ),
            ));
        }

        let mut file = create_memfd_file(target_name, expected_size, cloexec)?;
        let mut buf = vec![0u8; STREAM_COPY_BUF_BYTES];
        let mut written: u64 = 0;
        loop {
            let n = entry.read(&mut buf).map_err(|err| {
                (
                    err.raw_os_error().unwrap_or(libc::EIO),
                    format!("decompress {target_name}: {err}"),
                )
            })?;
            if n == 0 {
                break;
            }
            written = written.saturating_add(n as u64);
            if written > expected_size {
                return Err((
                    libc::EIO,
                    format!("tar entry {target_name} exceeded manifest size {expected_size}"),
                ));
            }
            file.write_all(&buf[..n]).map_err(|err| {
                (
                    err.raw_os_error().unwrap_or(libc::EIO),
                    format!("write memfd for {target_name}: {err}"),
                )
            })?;
        }
        if written != expected_size {
            return Err((
                libc::EIO,
                format!(
                    "tar entry {target_name} truncated: wrote {written} B, expected {expected_size} B"
                ),
            ));
        }
        file.seek(SeekFrom::Start(0)).map_err(|err| {
            (
                err.raw_os_error().unwrap_or(libc::EIO),
                format!("lseek(0) memfd for {target_name}: {err}"),
            )
        })?;
        seal_memfd_readonly(&file, target_name)?;
        return Ok(OwnedFd::from(file));
    }

    Err((
        libc::ENOENT,
        format!("manifest entry {target_name:?} not found in archive"),
    ))
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn create_memfd_file(name: &str, expected_size: u64, cloexec: bool) -> Result<File, (i32, String)> {
    use rustix::fs::{MemfdFlags, memfd_create};

    let mut flags = MemfdFlags::ALLOW_SEALING;
    if cloexec {
        flags |= MemfdFlags::CLOEXEC;
    }
    let fd = memfd_create(name, flags)
        .map_err(|err| (err.raw_os_error(), format!("memfd_create({name}): {err}")))?;
    let file = File::from(fd);
    if expected_size > 0 {
        file.set_len(expected_size).map_err(|err| {
            (
                err.raw_os_error().unwrap_or(libc::ENOMEM),
                format!("ftruncate memfd({name}, {expected_size}): {err}"),
            )
        })?;
    }
    Ok(file)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn seal_memfd_readonly(file: &File, name: &str) -> Result<(), (i32, String)> {
    use rustix::fs::{SealFlags, fcntl_add_seals};

    fcntl_add_seals(
        file.as_fd(),
        SealFlags::SEAL | SealFlags::SHRINK | SealFlags::GROW | SealFlags::WRITE,
    )
    .map_err(|err| (err.raw_os_error(), format!("F_ADD_SEALS({name}): {err}")))
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn create_memfd_file(name: &str, expected_size: u64, cloexec: bool) -> Result<File, (i32, String)> {
    use std::{fs::OpenOptions, os::unix::fs::OpenOptionsExt};

    static HOST_SEQ: AtomicU64 = AtomicU64::new(1);
    let seq = HOST_SEQ.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("asl-vdir-{}-{seq}-{name}", std::process::id()));
    let mut opts = OpenOptions::new();
    opts.create_new(true).read(true).write(true);
    if cloexec {
        opts.custom_flags(libc::O_CLOEXEC);
    }
    let file = opts.open(&path).map_err(|err| {
        (
            err.raw_os_error().unwrap_or(libc::EIO),
            format!("create host temp file {}: {err}", path.display()),
        )
    })?;
    let _ = std::fs::remove_file(&path);
    if expected_size > 0 {
        file.set_len(expected_size).map_err(|err| {
            (
                err.raw_os_error().unwrap_or(libc::EIO),
                format!("set_len host temp file: {err}"),
            )
        })?;
    }
    Ok(file)
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn seal_memfd_readonly(_file: &File, _name: &str) -> Result<(), (i32, String)> {
    Ok(())
}
