//! APK/ZIP archive inspection and ELF64 `PT_NOTE(ASL_EROFS)` payload locator backed by the
//! workspace `zip` (`default-features = false`) and `goblin` (`elf64`) crates.

use std::{fs::File, io, os::unix::fs::FileExt};

use goblin::{
    container::{Container, Ctx, Endian},
    elf::{
        Elf,
        header::{EI_CLASS, EI_DATA, ELFCLASS64, ELFDATA2LSB, EM_AARCH64, ET_DYN},
        note::NoteDataIterator,
        program_header::{PT_NOTE, ProgramHeader},
    },
    elf64::{header::SIZEOF_EHDR, program_header::SIZEOF_PHDR},
};
use thiserror::Error;
use zip::{CompressionMethod, ZipArchive, result::ZipError};

const EROFS_ENTRY_PREFIX: &str = "lib/arm64-v8a/libasl.erofs.";
const EROFS_ENTRY_SUFFIX: &str = ".so";
const NOTE_NAME_ASL_EROFS: &str = "ASL_EROFS";
const NOTE_TYPE_ASL_EROFS: u32 = 0x4153_4c01;
const NOTE_VERSION: u32 = 1;
const NOTE_DESC_MIN_BYTES: usize = 24;
const EROFS_BLOCK_SIZE: u32 = 16_384;
const EROFS_BLKSZBITS_16K: u8 = 14;
const EROFS_SUPERBLOCK_OFFSET: u64 = 1024;
const EROFS_SUPERBLOCK_MIN_BYTES: u64 = 128;
const EROFS_MAGIC_V1: u32 = 0xe0f5_e1e2;
const MAX_NOTE_BYTES: u64 = 1024 * 1024;
const MAX_PHDR_TABLE_BYTES: u64 = 1024 * 1024;
const POSIX_FILE_TYPE_MASK: u32 = 0o170_000;
const POSIX_FILE_TYPE_SYMLINK: u32 = 0o120_000;
const ZIP_READ_BUF_BYTES: usize = 64 * 1024;

#[derive(Debug, Error, uniffi::Error)]
pub enum ZipInspectError {
    #[error("Invalid archive inspect argument: {detail}")]
    InvalidArgument { detail: String },
    #[error("Archive entry not found: {entry}")]
    NotFound { entry: String },
    #[error("Archive contains forbidden symlink entry: {entry}")]
    ForbiddenSymlink { entry: String },
    #[error("Invalid archive or ELF64 EROFS wrapper: {detail}")]
    InvalidArchive { detail: String },
    #[error("Archive inspect I/O error (errno={errno}): {detail}")]
    Io { errno: i32, detail: String },
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NativeErofsPayloadRange {
    pub offset: u64,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NativeApkErofsLocation {
    pub entry_data_offset: u64,
    pub entry_lfh_offset: u64,
    pub entry_size: u64,
    pub entry_crc32: u32,
    pub payload_offset: u64,
    pub payload_size: u64,
}

/// Scans `apk_path` via `zip::ZipArchive` and returns all `lib/arm64-v8a/libasl.erofs.<dotted>.so`
/// entry names.
#[uniffi::export]
pub fn scan_apk_erofs_entries(apk_path: String) -> Result<Vec<String>, ZipInspectError> {
    validate_path(&apk_path, "APK path")?;
    let file = open_regular_file(&apk_path)?;
    let archive = ZipArchive::new(io::BufReader::with_capacity(ZIP_READ_BUF_BYTES, file))
        .map_err(|err| map_zip_err(&apk_path, err))?;
    let min_len = EROFS_ENTRY_PREFIX.len() + EROFS_ENTRY_SUFFIX.len() + 1;
    let mut entries = Vec::new();
    for name_res in archive.file_names() {
        let name = name_res.map_err(|err| map_zip_err(&apk_path, err))?;
        if name.len() >= min_len
            && name.starts_with(EROFS_ENTRY_PREFIX)
            && name.ends_with(EROFS_ENTRY_SUFFIX)
        {
            entries.push(name.into_owned());
        }
    }
    Ok(entries)
}

/// Locates a `ZIP_STORED` ELF64-wrapped EROFS entry (`entry_name`) inside `apk_path`, validates
/// its `PT_NOTE(ASL_EROFS)` descriptor and 16 KiB EROFS superblock via `goblin`, and returns both
/// ZIP entry offsets and the relative EROFS payload range.
///
/// Rejects encrypted entries and any non-`ZIP_STORED` (e.g. `DEFLATED`) compression method.
#[uniffi::export]
pub fn locate_apk_erofs_payload(
    apk_path: String,
    entry_name: String,
) -> Result<NativeApkErofsLocation, ZipInspectError> {
    validate_path(&apk_path, "APK path")?;
    if entry_name.is_empty() || entry_name.contains('\0') {
        return Err(ZipInspectError::InvalidArgument {
            detail: format!("invalid ZIP entry name {entry_name:?}"),
        });
    }
    let file = open_regular_file(&apk_path)?;
    let file_len = file
        .metadata()
        .map_err(|err| map_io_err(&format!("stat {apk_path}"), err))?
        .len();

    let (entry_data_offset, entry_lfh_offset, entry_size, entry_crc32, inner_file) = {
        let mut archive = ZipArchive::new(io::BufReader::with_capacity(ZIP_READ_BUF_BYTES, file))
            .map_err(|err| map_zip_err(&apk_path, err))?;
        let entry =
            archive
                .get_raw_by_raw_name(entry_name.as_bytes())
                .map_err(|err| match err {
                    ZipError::FileNotFound => ZipInspectError::NotFound {
                        entry: entry_name.clone(),
                    },
                    other => map_zip_err(&apk_path, other),
                })?;
        if entry.encrypted() {
            return Err(ZipInspectError::InvalidArchive {
                detail: format!("encrypted ZIP entry is not supported: {entry_name}"),
            });
        }
        if entry.compression() != CompressionMethod::Stored {
            return Err(ZipInspectError::InvalidArchive {
                detail: format!(
                    "ZIP entry {entry_name} must be STORED (found {:?})",
                    entry.compression()
                ),
            });
        }
        let size = entry.size();
        if entry.compressed_size() != size {
            return Err(ZipInspectError::InvalidArchive {
                detail: format!(
                    "ZIP_STORED entry {entry_name} has compSize={} != uncompSize={size}",
                    entry.compressed_size()
                ),
            });
        }
        let data_offset = entry
            .data_start()
            .ok_or_else(|| ZipInspectError::InvalidArchive {
                detail: format!("ZIP entry {entry_name} missing local file header data offset"),
            })?;
        let end = checked_add(data_offset, size, "ZIP entry end")?;
        if end > file_len {
            return Err(ZipInspectError::InvalidArchive {
                detail: format!(
                    "ZIP entry {entry_name} [{data_offset}..+{size}] exceeds archive length {file_len}"
                ),
            });
        }
        let lfh_offset = entry.header_start();
        let crc32 = entry.crc32();
        drop(entry);
        (
            data_offset,
            lfh_offset,
            size,
            crc32,
            archive.into_inner().into_inner(),
        )
    };

    let payload = parse_erofs_elf_note(&inner_file, entry_data_offset, entry_size)?;
    Ok(NativeApkErofsLocation {
        entry_data_offset,
        entry_lfh_offset,
        entry_size,
        entry_crc32,
        payload_offset: payload.offset,
        payload_size: payload.size,
    })
}

/// Locates and validates the embedded 16 KiB EROFS payload inside an extracted ELF64 `.so`
/// wrapper (`nativeLibraryDir/libasl.erofs.*.so`) via `goblin`.
#[uniffi::export]
pub fn locate_elf_erofs_payload(
    so_path: String,
) -> Result<NativeErofsPayloadRange, ZipInspectError> {
    validate_path(&so_path, "ELF path")?;
    let file = open_regular_file(&so_path)?;
    let file_len = file
        .metadata()
        .map_err(|err| map_io_err(&format!("stat {so_path}"), err))?
        .len();
    parse_erofs_elf_note(&file, 0, file_len)
}

/// Scans `zip_path`'s Central Directory via `zip::ZipArchive`, enforcing `max_entries` and
/// rejecting duplicate entry names or any POSIX symlink entry (`S_IFLNK`).
#[uniffi::export]
pub fn verify_zip_no_symlinks(zip_path: String, max_entries: u32) -> Result<(), ZipInspectError> {
    validate_path(&zip_path, "ZIP path")?;
    let file = open_regular_file(&zip_path)?;
    let archive = ZipArchive::new(io::BufReader::with_capacity(ZIP_READ_BUF_BYTES, file))
        .map_err(|err| map_zip_err(&zip_path, err))?;
    if archive.has_duplicate_names() {
        return Err(ZipInspectError::InvalidArchive {
            detail: format!("archive contains duplicate entry names: {zip_path}"),
        });
    }
    let count = archive.len();
    if count > max_entries as usize {
        return Err(ZipInspectError::InvalidArchive {
            detail: format!("archive exceeds maximum entry count ({max_entries}): found {count}"),
        });
    }
    for index in 0..count {
        let entry = archive
            .by_index_data(index)
            .map_err(|err| map_zip_err(&zip_path, err))?;
        let is_posix_symlink = entry
            .unix_mode()
            .is_some_and(|mode| (mode & POSIX_FILE_TYPE_MASK) == POSIX_FILE_TYPE_SYMLINK);
        if is_posix_symlink || entry.is_symlink() {
            let name = entry
                .name()
                .map(|n| n.into_owned())
                .unwrap_or_else(|_| String::from_utf8_lossy(entry.name_raw()).into_owned());
            return Err(ZipInspectError::ForbiddenSymlink { entry: name });
        }
    }
    Ok(())
}

fn parse_erofs_elf_note(
    file: &File,
    entry_offset: u64,
    entry_size: u64,
) -> Result<NativeErofsPayloadRange, ZipInspectError> {
    if entry_size < SIZEOF_EHDR as u64 {
        return Err(ZipInspectError::InvalidArchive {
            detail: format!("ELF entry too small: {entry_size}"),
        });
    }
    let mut ehdr_bytes = [0u8; SIZEOF_EHDR];
    read_exact_slice(file, entry_offset, &mut ehdr_bytes, "ELF64 header")?;
    let header = Elf::parse_header(&ehdr_bytes).map_err(|err| ZipInspectError::InvalidArchive {
        detail: format!("invalid ELF64 header: {err}"),
    })?;
    if header.e_ident[EI_CLASS] != ELFCLASS64 || header.e_ident[EI_DATA] != ELFDATA2LSB {
        return Err(ZipInspectError::InvalidArchive {
            detail: "expected little-endian ELF64".to_owned(),
        });
    }
    if header.e_type != ET_DYN || header.e_machine != EM_AARCH64 {
        return Err(ZipInspectError::InvalidArchive {
            detail: format!(
                "expected ET_DYN EM_AARCH64 ELF64, got type={} machine={}",
                header.e_type, header.e_machine
            ),
        });
    }
    let phentsize = usize::from(header.e_phentsize);
    let phnum = usize::from(header.e_phnum);
    if phentsize < SIZEOF_PHDR || phnum == 0 {
        return Err(ZipInspectError::InvalidArchive {
            detail: format!("invalid ELF64 program header table: size={phentsize} count={phnum}"),
        });
    }
    let ph_table_size = checked_mul(phnum as u64, phentsize as u64, "phdr table size")?;
    if ph_table_size > MAX_PHDR_TABLE_BYTES {
        return Err(ZipInspectError::InvalidArchive {
            detail: format!("ELF64 program header table too large: {ph_table_size}"),
        });
    }
    let ph_end = checked_add(header.e_phoff, ph_table_size, "phdr table end")?;
    if ph_end > entry_size {
        return Err(ZipInspectError::InvalidArchive {
            detail: "ELF64 program header table exceeds entry bounds".to_owned(),
        });
    }

    let ph_abs = checked_add(entry_offset, header.e_phoff, "phdr absolute offset")?;
    let mut ph_table = vec![0u8; ph_table_size as usize];
    read_exact_slice(file, ph_abs, &mut ph_table, "ELF64 program headers")?;

    let ctx = Ctx::new(Container::Big, Endian::Little);
    let phdrs = parse_program_headers(&ph_table, phentsize, phnum, ctx)?;
    for ph in phdrs {
        if ph.p_type != PT_NOTE {
            continue;
        }
        if let Some(found) = try_find_note_payload(file, entry_offset, entry_size, &ph, ctx)? {
            return Ok(found);
        }
    }
    Err(ZipInspectError::InvalidArchive {
        detail: "missing ASL_EROFS PT_NOTE in ELF64 wrapper".to_owned(),
    })
}

fn parse_program_headers(
    ph_table: &[u8],
    phentsize: usize,
    phnum: usize,
    ctx: Ctx,
) -> Result<Vec<ProgramHeader>, ZipInspectError> {
    if phentsize == SIZEOF_PHDR {
        return ProgramHeader::parse(ph_table, 0, phnum, ctx).map_err(|err| {
            ZipInspectError::InvalidArchive {
                detail: format!("parse ELF64 program headers failed: {err}"),
            }
        });
    }
    let mut phdrs = Vec::with_capacity(phnum);
    for i in 0..phnum {
        let start = i * phentsize;
        let parsed = ProgramHeader::parse(&ph_table[start..start + SIZEOF_PHDR], 0, 1, ctx)
            .map_err(|err| ZipInspectError::InvalidArchive {
                detail: format!("parse ELF64 program header #{i} failed: {err}"),
            })?;
        if let Some(ph) = parsed.into_iter().next() {
            phdrs.push(ph);
        }
    }
    Ok(phdrs)
}

fn try_find_note_payload(
    file: &File,
    entry_offset: u64,
    entry_size: u64,
    ph: &ProgramHeader,
    ctx: Ctx,
) -> Result<Option<NativeErofsPayloadRange>, ZipInspectError> {
    if ph.p_filesz < 12 || ph.p_filesz > MAX_NOTE_BYTES {
        return Err(ZipInspectError::InvalidArchive {
            detail: format!("invalid PT_NOTE size: {}", ph.p_filesz),
        });
    }
    let note_end = checked_add(ph.p_offset, ph.p_filesz, "PT_NOTE end")?;
    if note_end > entry_size {
        return Err(ZipInspectError::InvalidArchive {
            detail: "PT_NOTE exceeds ELF entry bounds".to_owned(),
        });
    }
    let note_abs = checked_add(entry_offset, ph.p_offset, "PT_NOTE absolute offset")?;
    let mut note_bytes = vec![0u8; ph.p_filesz as usize];
    read_exact_slice(file, note_abs, &mut note_bytes, "PT_NOTE payload")?;

    let align = if ph.p_align == 8 { 8 } else { 4 };
    let iter = NoteDataIterator {
        data: &note_bytes,
        size: note_bytes.len(),
        offset: 0,
        ctx: (align, ctx),
    };
    for item in iter {
        let note = item.map_err(|err| ZipInspectError::InvalidArchive {
            detail: format!("malformed PT_NOTE entry: {err}"),
        })?;
        if note.n_type != NOTE_TYPE_ASL_EROFS || note.name != NOTE_NAME_ASL_EROFS {
            continue;
        }
        if note.desc.len() < NOTE_DESC_MIN_BYTES {
            return Err(ZipInspectError::InvalidArchive {
                detail: format!("ASL_EROFS note desc too small: {}", note.desc.len()),
            });
        }
        let version = u32::from_le_bytes(note.desc[0..4].try_into().expect("4 bytes"));
        let block_size = u32::from_le_bytes(note.desc[4..8].try_into().expect("4 bytes"));
        let payload_offset = u64::from_le_bytes(note.desc[8..16].try_into().expect("8 bytes"));
        let payload_size = u64::from_le_bytes(note.desc[16..24].try_into().expect("8 bytes"));
        if version != NOTE_VERSION || block_size != EROFS_BLOCK_SIZE {
            return Err(ZipInspectError::InvalidArchive {
                detail: format!(
                    "unsupported ASL_EROFS note: version={version} blockSize={block_size}"
                ),
            });
        }
        if payload_size < EROFS_SUPERBLOCK_OFFSET + EROFS_SUPERBLOCK_MIN_BYTES {
            return Err(ZipInspectError::InvalidArchive {
                detail: format!("EROFS payload too small: {payload_size}"),
            });
        }
        let payload_end = checked_add(payload_offset, payload_size, "EROFS payload end")?;
        if payload_end > entry_size {
            return Err(ZipInspectError::InvalidArchive {
                detail: format!(
                    "EROFS payload [{payload_offset}..+{payload_size}] exceeds {entry_size}"
                ),
            });
        }
        verify_erofs_superblock(file, entry_offset, payload_offset)?;
        return Ok(Some(NativeErofsPayloadRange {
            offset: payload_offset,
            size: payload_size,
        }));
    }
    Ok(None)
}

fn verify_erofs_superblock(
    file: &File,
    entry_offset: u64,
    payload_offset: u64,
) -> Result<(), ZipInspectError> {
    let payload_abs = checked_add(
        entry_offset,
        payload_offset,
        "EROFS payload absolute offset",
    )?;
    let sb_abs = checked_add(
        payload_abs,
        EROFS_SUPERBLOCK_OFFSET,
        "EROFS superblock offset",
    )?;
    let mut sb = [0u8; 16];
    read_exact_slice(file, sb_abs, &mut sb, "EROFS superblock")?;
    let magic = u32::from_le_bytes(sb[0..4].try_into().expect("4 bytes"));
    let blkszbits = sb[12];
    if magic != EROFS_MAGIC_V1 || blkszbits != EROFS_BLKSZBITS_16K {
        return Err(ZipInspectError::InvalidArchive {
            detail: format!("invalid EROFS superblock: magic=0x{magic:x} blkszbits={blkszbits}"),
        });
    }
    Ok(())
}

fn validate_path(path: &str, label: &str) -> Result<(), ZipInspectError> {
    if path.is_empty() || path.contains('\0') {
        return Err(ZipInspectError::InvalidArgument {
            detail: format!("invalid {label} {path:?}"),
        });
    }
    Ok(())
}

fn open_regular_file(path: &str) -> Result<File, ZipInspectError> {
    let file = File::open(path).map_err(|err| map_io_err(&format!("open {path}"), err))?;
    let metadata = file
        .metadata()
        .map_err(|err| map_io_err(&format!("stat {path}"), err))?;
    if !metadata.is_file() {
        return Err(ZipInspectError::InvalidArgument {
            detail: format!("path is not a regular file: {path}"),
        });
    }
    Ok(file)
}

fn read_exact_slice(
    file: &File,
    offset: u64,
    buf: &mut [u8],
    label: &str,
) -> Result<(), ZipInspectError> {
    file.read_exact_at(buf, offset)
        .map_err(|err| match err.kind() {
            io::ErrorKind::UnexpectedEof => ZipInspectError::InvalidArchive {
                detail: format!("unexpected EOF reading {label} at offset={offset}"),
            },
            _ => map_io_err(&format!("read {label}"), err),
        })
}

fn checked_add(a: u64, b: u64, label: &str) -> Result<u64, ZipInspectError> {
    a.checked_add(b)
        .ok_or_else(|| ZipInspectError::InvalidArchive {
            detail: format!("{label} overflow: {a} + {b}"),
        })
}

fn checked_mul(a: u64, b: u64, label: &str) -> Result<u64, ZipInspectError> {
    a.checked_mul(b)
        .ok_or_else(|| ZipInspectError::InvalidArchive {
            detail: format!("{label} overflow: {a} * {b}"),
        })
}

fn map_zip_err(path: &str, err: ZipError) -> ZipInspectError {
    match err {
        ZipError::Io(io_err) => map_io_err(&format!("read ZIP {path}"), io_err),
        other => ZipInspectError::InvalidArchive {
            detail: format!("invalid ZIP archive {path}: {other}"),
        },
    }
}

fn map_io_err(op: &str, err: io::Error) -> ZipInspectError {
    ZipInspectError::Io {
        errno: err.raw_os_error().unwrap_or(libc::EIO),
        detail: format!("{op}: {err}"),
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write};

    use goblin::elf::{
        header::{EI_VERSION, EV_CURRENT},
        program_header::PF_R,
    };
    use tempfile::NamedTempFile;
    use zip::{ZipWriter, write::SimpleFileOptions};

    use super::*;

    fn make_erofs_payload(size: usize) -> Vec<u8> {
        let mut bytes: Vec<u8> = (0..size).map(|i| ((i * 73) & 0xFF) as u8).collect();
        bytes[1024..1028].copy_from_slice(&EROFS_MAGIC_V1.to_le_bytes());
        bytes[1024 + 12] = EROFS_BLKSZBITS_16K;
        bytes
    }

    fn pad_to(buf: &mut Vec<u8>, align: usize) {
        let rem = buf.len() % align;
        if rem != 0 {
            buf.resize(buf.len() + (align - rem), 0);
        }
    }

    fn wrap_elf64_note(payload: &[u8], p_align: u64, prepend_dummy: bool) -> Vec<u8> {
        let align = if p_align == 8 { 8usize } else { 4usize };
        let mut notes = Vec::new();
        let mut push_note = |name: &[u8], n_type: u32, desc: &[u8]| {
            notes.extend_from_slice(&(name.len() as u32).to_le_bytes());
            notes.extend_from_slice(&(desc.len() as u32).to_le_bytes());
            notes.extend_from_slice(&n_type.to_le_bytes());
            notes.extend_from_slice(name);
            pad_to(&mut notes, align);
            notes.extend_from_slice(desc);
            pad_to(&mut notes, align);
        };
        if prepend_dummy {
            push_note(b"GNU\0\0", 3, &[1u8]);
        }
        let mut desc = [0u8; 24];
        desc[0..4].copy_from_slice(&NOTE_VERSION.to_le_bytes());
        desc[4..8].copy_from_slice(&EROFS_BLOCK_SIZE.to_le_bytes());
        desc[8..16].copy_from_slice(&16_384u64.to_le_bytes());
        desc[16..24].copy_from_slice(&(payload.len() as u64).to_le_bytes());
        push_note(b"ASL_EROFS\0", NOTE_TYPE_ASL_EROFS, &desc);

        let header_size = 16_384usize;
        let mut out = vec![0u8; header_size + payload.len()];
        out[0..4].copy_from_slice(b"\x7fELF");
        out[EI_CLASS] = ELFCLASS64;
        out[EI_DATA] = ELFDATA2LSB;
        out[EI_VERSION] = EV_CURRENT;
        out[16..18].copy_from_slice(&ET_DYN.to_le_bytes());
        out[18..20].copy_from_slice(&EM_AARCH64.to_le_bytes());
        out[20..24].copy_from_slice(&u32::from(EV_CURRENT).to_le_bytes());
        out[32..40].copy_from_slice(&64u64.to_le_bytes());
        out[52..54].copy_from_slice(&64u16.to_le_bytes());
        out[54..56].copy_from_slice(&56u16.to_le_bytes());
        out[56..58].copy_from_slice(&1u16.to_le_bytes());

        let note_off = 128u64;
        out[64..68].copy_from_slice(&PT_NOTE.to_le_bytes());
        out[68..72].copy_from_slice(&PF_R.to_le_bytes());
        out[72..80].copy_from_slice(&note_off.to_le_bytes());
        out[80..88].copy_from_slice(&note_off.to_le_bytes());
        out[88..96].copy_from_slice(&note_off.to_le_bytes());
        out[96..104].copy_from_slice(&(notes.len() as u64).to_le_bytes());
        out[104..112].copy_from_slice(&(notes.len() as u64).to_le_bytes());
        out[112..120].copy_from_slice(&p_align.to_le_bytes());

        out[note_off as usize..note_off as usize + notes.len()].copy_from_slice(&notes);
        out[header_size..].copy_from_slice(payload);
        out
    }

    fn write_temp(bytes: &[u8]) -> NamedTempFile {
        let mut f = NamedTempFile::new().expect("temp file");
        f.write_all(bytes).expect("write temp");
        f.flush().expect("flush temp");
        f
    }

    fn write_zip(entries: &[(&str, &[u8], SimpleFileOptions)]) -> Vec<u8> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        for &(name, data, opts) in entries {
            writer.start_file(name, opts).expect("start_file");
            writer.write_all(data).expect("write_all");
        }
        writer.finish().expect("finish").into_inner()
    }

    #[test]
    fn locates_erofs_in_elf_and_stored_apk_including_zip64_and_palign8() {
        let payload = make_erofs_payload(16_384 * 2);
        let so4 = wrap_elf64_note(&payload, 4, true);
        let so8 = wrap_elf64_note(&payload, 8, true);

        let so_file = write_temp(&so4);
        let range = locate_elf_erofs_payload(so_file.path().to_string_lossy().into_owned())
            .expect("locate in standalone ELF");
        assert_eq!(range.offset, 16_384);
        assert_eq!(range.size, payload.len() as u64);

        let aligned = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Stored)
            .with_android_alignment(16_384);
        let zip64 = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Stored)
            .large_file(true);
        let entry4 = "lib/arm64-v8a/libasl.erofs.fonts.so";
        let entry8 = "lib/arm64-v8a/libasl.erofs.features.graphics.so";
        let apk_bytes = write_zip(&[
            (
                "AndroidManifest.xml",
                b"manifest",
                SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
            ),
            (entry4, &so4, aligned),
            (entry8, &so8, zip64),
        ]);
        let apk_file = write_temp(&apk_bytes);
        let apk_path = apk_file.path().to_string_lossy().into_owned();

        let scanned = scan_apk_erofs_entries(apk_path.clone()).expect("scan");
        assert_eq!(scanned, vec![entry4.to_owned(), entry8.to_owned()]);

        let loc4 = locate_apk_erofs_payload(apk_path.clone(), entry4.to_owned()).expect("loc4");
        assert_eq!((loc4.entry_data_offset + loc4.payload_offset) % 16_384, 0);
        assert_eq!(loc4.payload_offset, 16_384);
        assert_eq!(loc4.payload_size, payload.len() as u64);
        let abs = (loc4.entry_data_offset + loc4.payload_offset) as usize;
        assert_eq!(&apk_bytes[abs..abs + payload.len()], payload.as_slice());

        let loc8 = locate_apk_erofs_payload(apk_path.clone(), entry8.to_owned()).expect("loc8");
        assert_eq!(loc8.payload_offset, 16_384);
        assert_eq!(loc8.payload_size, payload.len() as u64);

        let not_found =
            locate_apk_erofs_payload(apk_path, "lib/arm64-v8a/libasl.erofs.missing.so".to_owned())
                .expect_err("missing entry");
        assert!(matches!(not_found, ZipInspectError::NotFound { .. }));
    }

    #[test]
    fn rejects_non_stored_and_encrypted_apk_entries() {
        let payload = make_erofs_payload(16_384);
        let so = wrap_elf64_note(&payload, 4, false);
        let entry = "lib/arm64-v8a/libasl.erofs.fonts.so";
        let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);

        // Patch method to DEFLATED (8).
        let mut deflated = write_zip(&[(entry, &so, stored)]);
        let lfh = deflated
            .windows(4)
            .position(|w| w == b"PK\x03\x04")
            .unwrap();
        let cd = deflated
            .windows(4)
            .position(|w| w == b"PK\x01\x02")
            .unwrap();
        deflated[lfh + 8..lfh + 10].copy_from_slice(&8u16.to_le_bytes());
        deflated[cd + 10..cd + 12].copy_from_slice(&8u16.to_le_bytes());
        let deflated_file = write_temp(&deflated);
        let err = locate_apk_erofs_payload(
            deflated_file.path().to_string_lossy().into_owned(),
            entry.to_owned(),
        )
        .expect_err("deflated must fail");
        assert!(matches!(err, ZipInspectError::InvalidArchive { .. }));

        // Patch GP bit 0 (encrypted).
        let mut encrypted = write_zip(&[(entry, &so, stored)]);
        let lfh = encrypted
            .windows(4)
            .position(|w| w == b"PK\x03\x04")
            .unwrap();
        let cd = encrypted
            .windows(4)
            .position(|w| w == b"PK\x01\x02")
            .unwrap();
        encrypted[lfh + 6..lfh + 8].copy_from_slice(&1u16.to_le_bytes());
        encrypted[cd + 8..cd + 10].copy_from_slice(&1u16.to_le_bytes());
        let encrypted_file = write_temp(&encrypted);
        let err = locate_apk_erofs_payload(
            encrypted_file.path().to_string_lossy().into_owned(),
            entry.to_owned(),
        )
        .expect_err("encrypted must fail");
        assert!(matches!(err, ZipInspectError::InvalidArchive { .. }));
    }

    #[test]
    fn verify_zip_no_symlinks_accepts_regular_and_rejects_symlinks_and_oversized_counts() {
        let regular = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Stored)
            .unix_permissions(0o100_644);
        let ok_bytes = write_zip(&[
            ("meta.json", b"{}", regular),
            ("driver.so", b"\x7fELF", regular),
        ]);
        let ok_file = write_temp(&ok_bytes);
        verify_zip_no_symlinks(ok_file.path().to_string_lossy().into_owned(), 16)
            .expect("regular zip allowed");

        let too_many = verify_zip_no_symlinks(ok_file.path().to_string_lossy().into_owned(), 1)
            .expect_err("entry count cap");
        assert!(matches!(too_many, ZipInspectError::InvalidArchive { .. }));

        let mut sym_writer = ZipWriter::new(Cursor::new(Vec::new()));
        sym_writer
            .add_symlink(
                "link.so",
                "/etc/passwd",
                SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
            )
            .expect("add symlink");
        let sym_bytes = sym_writer
            .finish()
            .expect("finish symlink zip")
            .into_inner();
        let sym_file = write_temp(&sym_bytes);
        let err = verify_zip_no_symlinks(sym_file.path().to_string_lossy().into_owned(), 16)
            .expect_err("symlink must be rejected");
        assert!(matches!(err, ZipInspectError::ForbiddenSymlink { entry } if entry == "link.so"));
    }

    fn replace_all_bytes(haystack: &mut [u8], needle: &[u8], replacement: &[u8]) {
        assert_eq!(needle.len(), replacement.len());
        let mut i = 0;
        while i + needle.len() <= haystack.len() {
            if &haystack[i..i + needle.len()] == needle {
                haystack[i..i + needle.len()].copy_from_slice(replacement);
                i += needle.len();
            } else {
                i += 1;
            }
        }
    }

    #[test]
    fn verify_zip_no_symlinks_rejects_duplicate_names_and_scans_central_directory_only() {
        let regular = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Stored)
            .unix_permissions(0o100_644);

        // Entry 0 is a symlink shadowed by Entry 1 (regular file) with the exact same name.
        let mut dup_writer = ZipWriter::new(Cursor::new(Vec::new()));
        dup_writer
            .add_symlink(
                "dup_a.so",
                "/etc/passwd",
                SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
            )
            .expect("add symlink");
        dup_writer
            .start_file("dup_b.so", regular)
            .expect("start regular shadowing entry");
        dup_writer.write_all(b"\x7fELF").expect("write regular");
        let mut dup_bytes = dup_writer.finish().expect("finish dup zip").into_inner();
        replace_all_bytes(&mut dup_bytes, b"dup_b.so", b"dup_a.so");
        let dup_file = write_temp(&dup_bytes);
        let err = verify_zip_no_symlinks(dup_file.path().to_string_lossy().into_owned(), 16)
            .expect_err("duplicate entry shadowing symlink must be rejected");
        assert!(matches!(err, ZipInspectError::InvalidArchive { .. }));

        // Duplicate regular entries cannot bypass max_entries via deduplicated IndexMap length.
        let mut dup_regular = write_zip(&[
            ("same_1.so", b"one", regular),
            ("same_2.so", b"two", regular),
        ]);
        replace_all_bytes(&mut dup_regular, b"same_2.so", b"same_1.so");
        let dup_regular_file = write_temp(&dup_regular);
        let err = verify_zip_no_symlinks(dup_regular_file.path().to_string_lossy().into_owned(), 1)
            .expect_err("duplicate entries must be rejected even when unique count <= max_entries");
        assert!(matches!(err, ZipInspectError::InvalidArchive { .. }));

        // Corrupting the LFH signature proves verification reads Central Directory only
        // (`by_index_data`), without seeking to Local File Headers (`by_index_raw`).
        let mut cd_only = write_zip(&[("driver.so", b"\x7fELF", regular)]);
        let lfh = cd_only.windows(4).position(|w| w == b"PK\x03\x04").unwrap();
        cd_only[lfh..lfh + 4].copy_from_slice(b"\x00\x00\x00\x00");
        let cd_only_file = write_temp(&cd_only);
        verify_zip_no_symlinks(cd_only_file.path().to_string_lossy().into_owned(), 16)
            .expect("central-directory-only scan should not read local file headers");
    }
}
