//! ELF64 little-endian AArch64 shared-library metadata and export inspector backed by `goblin`.

use std::{
    collections::HashSet,
    fs::File,
    io::{self, Read},
};

use goblin::elf::{
    Elf,
    header::{EI_CLASS, ELFCLASS64, EM_AARCH64, ET_DYN},
    program_header::PT_LOAD,
    section_header::SHN_UNDEF,
    sym::{STB_GLOBAL, STB_WEAK},
};
use thiserror::Error;

const MAX_ELF_FILE_BYTES: u64 = 128 * 1024 * 1024;
const PAGE_ALIGN_16K: u64 = 16_384;

#[derive(Debug, Error, uniffi::Error)]
pub enum ElfInspectError {
    #[error("Invalid ELF inspect argument: {detail}")]
    InvalidArgument { detail: String },
    #[error("Invalid ELF64 AArch64 shared library: {detail}")]
    InvalidElf { detail: String },
    #[error("ELF inspect I/O error (errno={errno}): {detail}")]
    Io { errno: i32, detail: String },
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NativeElf64SharedLibraryInfo {
    pub file_size: u64,
    pub min_load_align: u64,
    pub is_16kb_aligned: bool,
    pub soname: Option<String>,
    pub needed_libraries: Vec<String>,
    pub missing_exports: Vec<String>,
}

/// Validates that `path` is a readable, regular ELF64 little-endian AArch64 shared library
/// (`ET_DYN`) within the 128 MiB limit and inspects its `PT_LOAD` alignment, `DT_SONAME`,
/// `DT_NEEDED` entries, and required dynamic symbol exports.
#[uniffi::export]
pub fn inspect_elf64_shared_library(
    path: String,
    required_exports: Vec<String>,
) -> Result<NativeElf64SharedLibraryInfo, ElfInspectError> {
    if path.is_empty() || path.contains('\0') {
        return Err(ElfInspectError::InvalidArgument {
            detail: format!("invalid ELF path {path:?}"),
        });
    }
    let required = normalize_required_exports(required_exports)?;
    let bytes = read_bounded_regular_file(&path)?;
    inspect_elf64_bytes(&bytes, &required)
}

fn normalize_required_exports(
    required_exports: Vec<String>,
) -> Result<Vec<String>, ElfInspectError> {
    let mut seen = HashSet::new();
    let mut normalized = Vec::with_capacity(required_exports.len());
    for raw in required_exports {
        let name = raw.trim();
        if name.is_empty() || name.contains('\0') {
            return Err(ElfInspectError::InvalidArgument {
                detail: format!("invalid required export symbol {raw:?}"),
            });
        }
        if seen.insert(name.to_owned()) {
            normalized.push(name.to_owned());
        }
    }
    Ok(normalized)
}

fn read_bounded_regular_file(path: &str) -> Result<Vec<u8>, ElfInspectError> {
    let file = File::open(path).map_err(|err| map_io_err(&format!("open {path}"), err))?;
    let metadata = file
        .metadata()
        .map_err(|err| map_io_err(&format!("stat {path}"), err))?;
    if !metadata.is_file() {
        return Err(ElfInspectError::InvalidArgument {
            detail: format!("path is not a regular file: {path}"),
        });
    }
    let initial_size = metadata.len();
    if initial_size > MAX_ELF_FILE_BYTES {
        return Err(ElfInspectError::InvalidArgument {
            detail: format!(
                "ELF file {path} exceeds {MAX_ELF_FILE_BYTES} byte limit: {initial_size} bytes"
            ),
        });
    }
    let mut bytes = Vec::with_capacity(usize::try_from(initial_size).unwrap_or(0));
    file.take(MAX_ELF_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| map_io_err(&format!("read {path}"), err))?;
    if bytes.len() as u64 > MAX_ELF_FILE_BYTES {
        return Err(ElfInspectError::InvalidArgument {
            detail: format!("ELF file {path} exceeded {MAX_ELF_FILE_BYTES} byte limit"),
        });
    }
    Ok(bytes)
}

fn inspect_elf64_bytes(
    bytes: &[u8],
    required_exports: &[String],
) -> Result<NativeElf64SharedLibraryInfo, ElfInspectError> {
    let elf = Elf::parse(bytes).map_err(|err| ElfInspectError::InvalidElf {
        detail: format!("parse ELF failed: {err}"),
    })?;
    validate_elf64_aarch64_dyn(&elf)?;

    let mut min_load_align: Option<u64> = None;
    let mut is_16kb_aligned = true;
    for ph in &elf.program_headers {
        if ph.p_type != PT_LOAD {
            continue;
        }
        let align = ph.p_align;
        if !align.is_power_of_two() || align < PAGE_ALIGN_16K {
            is_16kb_aligned = false;
        }
        min_load_align = Some(min_load_align.map_or(align, |cur| cur.min(align)));
    }
    let min_load_align = min_load_align.ok_or_else(|| ElfInspectError::InvalidElf {
        detail: "ELF contains no PT_LOAD program headers".to_owned(),
    })?;

    let missing_exports = find_missing_exports(&elf, required_exports);
    Ok(NativeElf64SharedLibraryInfo {
        file_size: bytes.len() as u64,
        min_load_align,
        is_16kb_aligned,
        soname: elf.soname.map(str::to_owned),
        needed_libraries: elf.libraries.iter().map(|s| (*s).to_owned()).collect(),
        missing_exports,
    })
}

fn validate_elf64_aarch64_dyn(elf: &Elf<'_>) -> Result<(), ElfInspectError> {
    let header = &elf.header;
    if header.e_ident[EI_CLASS] != ELFCLASS64 {
        return Err(ElfInspectError::InvalidElf {
            detail: format!(
                "expected ELFCLASS64 ({ELFCLASS64}), got {}",
                header.e_ident[EI_CLASS]
            ),
        });
    }
    if !elf.little_endian {
        return Err(ElfInspectError::InvalidElf {
            detail: "expected little-endian ELF64".to_owned(),
        });
    }
    if header.e_type != ET_DYN {
        return Err(ElfInspectError::InvalidElf {
            detail: format!("expected ET_DYN ({ET_DYN}), got {}", header.e_type),
        });
    }
    if header.e_machine != EM_AARCH64 {
        return Err(ElfInspectError::InvalidElf {
            detail: format!(
                "expected EM_AARCH64 ({EM_AARCH64}), got {}",
                header.e_machine
            ),
        });
    }
    Ok(())
}

fn find_missing_exports(elf: &Elf<'_>, required_exports: &[String]) -> Vec<String> {
    if required_exports.is_empty() {
        return Vec::new();
    }
    let mut exported = HashSet::new();
    for sym in &elf.dynsyms {
        if sym.is_import()
            || sym.st_shndx == SHN_UNDEF as usize
            || !matches!(sym.st_bind(), STB_GLOBAL | STB_WEAK)
        {
            continue;
        }
        if let Some(name) = elf.dynstrtab.get_at(sym.st_name) {
            exported.insert(name);
        }
    }
    required_exports
        .iter()
        .filter(|name| !exported.contains(name.as_str()))
        .cloned()
        .collect()
}

fn map_io_err(op: &str, err: io::Error) -> ElfInspectError {
    ElfInspectError::Io {
        errno: err.raw_os_error().unwrap_or(libc::EIO),
        detail: format!("{op}: {err}"),
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use goblin::elf::{
        dynamic::{
            DT_HASH, DT_NEEDED, DT_NULL, DT_SONAME, DT_STRSZ, DT_STRTAB, DT_SYMENT, DT_SYMTAB,
        },
        header::{
            EI_DATA, EI_VERSION, ELFCLASS32, ELFDATA2LSB, ELFDATA2MSB, EM_X86_64, ET_EXEC,
            EV_CURRENT,
        },
        program_header::{PF_R, PF_X, PT_DYNAMIC},
        sym::{STB_LOCAL, STT_FUNC},
    };
    use tempfile::{NamedTempFile, TempDir};

    use super::*;

    struct ElfFixtureSpec<'a> {
        ei_class: u8,
        ei_data: u8,
        e_type: u16,
        e_machine: u16,
        load_aligns: &'a [u64],
        soname: Option<&'a str>,
        needed: &'a [&'a str],
        symbols: &'a [(&'a str, u8, u16)],
    }

    impl Default for ElfFixtureSpec<'static> {
        fn default() -> Self {
            Self {
                ei_class: ELFCLASS64,
                ei_data: ELFDATA2LSB,
                e_type: ET_DYN,
                e_machine: EM_AARCH64,
                load_aligns: &[PAGE_ALIGN_16K],
                soname: Some("libvulkan.test.so"),
                needed: &["liblog.so", "libc.so"],
                symbols: &[
                    ("vk_icdGetInstanceProcAddr", STB_GLOBAL, 1),
                    ("vk_weak_helper", STB_WEAK, 1),
                    ("vk_local_only", STB_LOCAL, 1),
                    ("vk_imported_undef", STB_GLOBAL, 0),
                ],
            }
        }
    }

    fn build_strtab(spec: &ElfFixtureSpec<'_>) -> (Vec<u8>, Option<u64>, Vec<u64>, Vec<u32>) {
        let mut strtab = vec![0u8];
        let mut push_str = |s: &str| {
            let off = strtab.len();
            strtab.extend_from_slice(s.as_bytes());
            strtab.push(0);
            off
        };
        let soname_off = spec.soname.map(|s| push_str(s) as u64);
        let needed_offs: Vec<u64> = spec.needed.iter().map(|s| push_str(s) as u64).collect();
        let sym_offs: Vec<u32> = spec
            .symbols
            .iter()
            .map(|(name, _, _)| push_str(name) as u32)
            .collect();
        (strtab, soname_off, needed_offs, sym_offs)
    }

    fn build_elf_fixture(spec: &ElfFixtureSpec<'_>) -> Vec<u8> {
        let (strtab, soname_off, needed_offs, sym_offs) = build_strtab(spec);
        let ph_count = spec.load_aligns.len() + 1;
        let data_off = 64usize + ph_count * 56;
        let strtab_off = data_off;
        let symtab_off = align_up(strtab_off + strtab.len(), 8);
        let sym_count = 1 + spec.symbols.len();
        let hash_off = align_up(symtab_off + sym_count * 24, 4);
        let dyn_off = align_up(hash_off + (2 + 1 + sym_count) * 4, 8);

        let mut dyn_entries = vec![
            (DT_STRTAB, strtab_off as u64),
            (DT_STRSZ, strtab.len() as u64),
            (DT_SYMTAB, symtab_off as u64),
            (DT_SYMENT, 24u64),
            (DT_HASH, hash_off as u64),
        ];
        if let Some(off) = soname_off {
            dyn_entries.push((DT_SONAME, off));
        }
        for off in needed_offs {
            dyn_entries.push((DT_NEEDED, off));
        }
        dyn_entries.push((DT_NULL, 0));
        let dyn_size = dyn_entries.len() * 16;
        let total_size = dyn_off + dyn_size;

        let mut buf = vec![0u8; total_size];
        write_ehdr(&mut buf, spec, ph_count as u16);
        for (i, &align) in spec.load_aligns.iter().enumerate() {
            let ph_off = 64 + i * 56;
            write_phdr(
                &mut buf[ph_off..ph_off + 56],
                PT_LOAD,
                PF_R | PF_X,
                0,
                total_size as u64,
                align,
            );
        }
        let dyn_ph_off = 64 + spec.load_aligns.len() * 56;
        write_phdr(
            &mut buf[dyn_ph_off..dyn_ph_off + 56],
            PT_DYNAMIC,
            PF_R,
            dyn_off as u64,
            dyn_size as u64,
            8,
        );

        buf[strtab_off..strtab_off + strtab.len()].copy_from_slice(&strtab);
        for (i, &(_, bind, shndx)) in spec.symbols.iter().enumerate() {
            let off = symtab_off + (i + 1) * 24;
            write_u32_le(&mut buf[off..off + 4], sym_offs[i]);
            buf[off + 4] = (bind << 4) | STT_FUNC;
            write_u16_le(&mut buf[off + 6..off + 8], shndx);
            write_u64_le(
                &mut buf[off + 8..off + 16],
                if shndx == 0 { 0 } else { 0x1000 },
            );
        }
        write_u32_le(&mut buf[hash_off..hash_off + 4], 1);
        write_u32_le(&mut buf[hash_off + 4..hash_off + 8], sym_count as u32);
        write_u32_le(
            &mut buf[hash_off + 8..hash_off + 12],
            u32::from(sym_count > 1),
        );
        for (i, &(tag, val)) in dyn_entries.iter().enumerate() {
            let off = dyn_off + i * 16;
            write_u64_le(&mut buf[off..off + 8], tag);
            write_u64_le(&mut buf[off + 8..off + 16], val);
        }
        buf
    }

    fn write_ehdr(buf: &mut [u8], spec: &ElfFixtureSpec<'_>, ph_count: u16) {
        buf[0..4].copy_from_slice(b"\x7fELF");
        buf[EI_CLASS] = spec.ei_class;
        buf[EI_DATA] = spec.ei_data;
        buf[EI_VERSION] = EV_CURRENT;
        let put_u16 = if spec.ei_data == ELFDATA2MSB {
            u16::to_be_bytes
        } else {
            u16::to_le_bytes
        };
        let put_u32 = if spec.ei_data == ELFDATA2MSB {
            u32::to_be_bytes
        } else {
            u32::to_le_bytes
        };
        let put_u64 = if spec.ei_data == ELFDATA2MSB {
            u64::to_be_bytes
        } else {
            u64::to_le_bytes
        };
        buf[16..18].copy_from_slice(&put_u16(spec.e_type));
        buf[18..20].copy_from_slice(&put_u16(spec.e_machine));
        buf[20..24].copy_from_slice(&put_u32(u32::from(EV_CURRENT)));
        buf[32..40].copy_from_slice(&put_u64(64));
        buf[52..54].copy_from_slice(&put_u16(64));
        buf[54..56].copy_from_slice(&put_u16(56));
        buf[56..58].copy_from_slice(&put_u16(ph_count));
        buf[58..60].copy_from_slice(&put_u16(64));
    }

    fn write_phdr(dst: &mut [u8], p_type: u32, p_flags: u32, off: u64, size: u64, align: u64) {
        write_u32_le(&mut dst[0..4], p_type);
        write_u32_le(&mut dst[4..8], p_flags);
        write_u64_le(&mut dst[8..16], off);
        write_u64_le(&mut dst[16..24], off);
        write_u64_le(&mut dst[24..32], off);
        write_u64_le(&mut dst[32..40], size);
        write_u64_le(&mut dst[40..48], size);
        write_u64_le(&mut dst[48..56], align);
    }

    fn write_u16_le(dst: &mut [u8], val: u16) {
        dst.copy_from_slice(&val.to_le_bytes());
    }

    fn write_u32_le(dst: &mut [u8], val: u32) {
        dst.copy_from_slice(&val.to_le_bytes());
    }

    fn write_u64_le(dst: &mut [u8], val: u64) {
        dst.copy_from_slice(&val.to_le_bytes());
    }

    fn align_up(value: usize, align: usize) -> usize {
        (value + (align - 1)) & !(align - 1)
    }

    fn write_temp_file(bytes: &[u8]) -> NamedTempFile {
        let mut file = NamedTempFile::new().unwrap();
        file.write_all(bytes).unwrap();
        file.flush().unwrap();
        file
    }

    #[test]
    fn inspects_valid_16kb_aligned_library_and_exports() {
        let bytes = build_elf_fixture(&ElfFixtureSpec::default());
        let file = write_temp_file(&bytes);
        let info = inspect_elf64_shared_library(
            file.path().to_string_lossy().into_owned(),
            vec![
                " vk_weak_helper ".to_owned(),
                "vk_icdGetInstanceProcAddr".to_owned(),
                "vk_weak_helper".to_owned(),
            ],
        )
        .unwrap();
        assert_eq!(info.file_size, bytes.len() as u64);
        assert_eq!(info.min_load_align, PAGE_ALIGN_16K);
        assert!(info.is_16kb_aligned);
        assert_eq!(info.soname.as_deref(), Some("libvulkan.test.so"));
        assert_eq!(info.needed_libraries, vec!["liblog.so", "libc.so"]);
        assert!(info.missing_exports.is_empty());
    }

    #[test]
    fn reports_missing_local_undefined_and_absent_exports_in_order() {
        let bytes = build_elf_fixture(&ElfFixtureSpec::default());
        let info = inspect_elf64_bytes(
            &bytes,
            &[
                "vk_absent".to_owned(),
                "vk_local_only".to_owned(),
                "vk_icdGetInstanceProcAddr".to_owned(),
                "vk_imported_undef".to_owned(),
            ],
        )
        .unwrap();
        assert_eq!(
            info.missing_exports,
            vec!["vk_absent", "vk_local_only", "vk_imported_undef"]
        );
    }

    #[test]
    fn detects_4kb_and_non_power_of_two_load_alignment() {
        let spec_4k = ElfFixtureSpec {
            load_aligns: &[PAGE_ALIGN_16K, 4096],
            ..ElfFixtureSpec::default()
        };
        let info_4k = inspect_elf64_bytes(&build_elf_fixture(&spec_4k), &[]).unwrap();
        assert_eq!(info_4k.min_load_align, 4096);
        assert!(!info_4k.is_16kb_aligned);

        let spec_np2 = ElfFixtureSpec {
            load_aligns: &[24_576],
            ..ElfFixtureSpec::default()
        };
        let info_np2 = inspect_elf64_bytes(&build_elf_fixture(&spec_np2), &[]).unwrap();
        assert_eq!(info_np2.min_load_align, 24_576);
        assert!(!info_np2.is_16kb_aligned);
    }

    #[test]
    fn rejects_invalid_elf_headers_and_missing_load_segments() {
        let invalid_cases = [
            (
                "wrong_class",
                ElfFixtureSpec {
                    ei_class: ELFCLASS32,
                    ..ElfFixtureSpec::default()
                },
            ),
            (
                "wrong_endian",
                ElfFixtureSpec {
                    ei_data: ELFDATA2MSB,
                    ..ElfFixtureSpec::default()
                },
            ),
            (
                "wrong_type",
                ElfFixtureSpec {
                    e_type: ET_EXEC,
                    ..ElfFixtureSpec::default()
                },
            ),
            (
                "wrong_machine",
                ElfFixtureSpec {
                    e_machine: EM_X86_64,
                    ..ElfFixtureSpec::default()
                },
            ),
            (
                "no_pt_load",
                ElfFixtureSpec {
                    load_aligns: &[],
                    ..ElfFixtureSpec::default()
                },
            ),
        ];
        for (label, spec) in invalid_cases {
            let err = inspect_elf64_bytes(&build_elf_fixture(&spec), &[])
                .expect_err(&format!("{label} must fail"));
            assert!(
                matches!(err, ElfInspectError::InvalidElf { .. }),
                "{label} returned {err:?}"
            );
        }

        let err = inspect_elf64_bytes(b"not-an-elf-binary", &[]).unwrap_err();
        assert!(matches!(err, ElfInspectError::InvalidElf { .. }));
    }

    #[test]
    fn rejects_invalid_arguments_and_missing_file() {
        let empty_err = inspect_elf64_shared_library(String::new(), vec![]).unwrap_err();
        assert!(matches!(empty_err, ElfInspectError::InvalidArgument { .. }));

        let nul_err = inspect_elf64_shared_library("/tmp/a\0b".to_owned(), vec![]).unwrap_err();
        assert!(matches!(nul_err, ElfInspectError::InvalidArgument { .. }));

        let valid = write_temp_file(&build_elf_fixture(&ElfFixtureSpec::default()));
        let bad_sym = inspect_elf64_shared_library(
            valid.path().to_string_lossy().into_owned(),
            vec!["   ".to_owned()],
        )
        .unwrap_err();
        assert!(matches!(bad_sym, ElfInspectError::InvalidArgument { .. }));

        let dir = TempDir::new().unwrap();
        let dir_err =
            inspect_elf64_shared_library(dir.path().to_string_lossy().into_owned(), vec![])
                .unwrap_err();
        assert!(matches!(dir_err, ElfInspectError::InvalidArgument { .. }));

        let missing = dir.path().join("does-not-exist.so");
        let io_err = inspect_elf64_shared_library(missing.to_string_lossy().into_owned(), vec![])
            .unwrap_err();
        assert!(matches!(io_err, ElfInspectError::Io { .. }));
    }
}
