//! x86_64 ELF 元数据与装载约束；二进制解析复用 goblin。
use goblin::elf::{
    Elf,
    header::{EM_X86_64, ET_DYN, ET_EXEC},
    program_header::{PT_INTERP, PT_LOAD, PT_PHDR},
    reloc::{
        R_X86_64_64, R_X86_64_GLOB_DAT, R_X86_64_JUMP_SLOT, R_X86_64_NONE, R_X86_64_PC32,
        R_X86_64_RELATIVE,
    },
    section_header::{SHN_ABS, SHN_UNDEF},
    sym::STB_WEAK,
};

const HEADER_SIZE: u16 = 64;
const PROGRAM_SIZE: u16 = 56;

#[derive(Clone, Debug)]
pub struct LoadSegment {
    pub offset: u64,
    pub vaddr: u64,
    pub filesz: u64,
    pub memsz: u64,
    pub flags: u32,
    pub align: u64,
}

#[derive(Clone, Debug)]
pub struct DynamicSymbol {
    pub name: String,
    pub value: u64,
    pub section: usize,
    pub bind: u8,
}

#[derive(Clone, Debug)]
pub struct DynamicRelocation {
    pub offset: u64,
    pub addend: i64,
    pub symbol: usize,
    pub kind: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RelocationValue {
    None,
    Absolute(u64),
    Relative(i32),
}

#[derive(Clone, Debug)]
pub struct Image {
    pub kind: u16,
    pub entry: u64,
    pub phdr: u64,
    pub phent: u16,
    pub phnum: u16,
    pub segments: Vec<LoadSegment>,
    pub symbols: Vec<DynamicSymbol>,
    pub relocations: Vec<DynamicRelocation>,
}

impl Image {
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        let elf = Elf::parse(bytes).map_err(|error| error.to_string())?;
        if !elf.is_64 || !elf.little_endian || elf.header.e_machine != EM_X86_64 {
            return Err("expected a little-endian x86_64 ELF".into());
        }
        if elf.header.e_type != ET_EXEC && elf.header.e_type != ET_DYN {
            return Err("expected x86_64 ET_EXEC or ET_DYN".into());
        }
        if elf.header.e_ehsize != HEADER_SIZE {
            return Err("expected a 64-byte x86_64 ELF header".into());
        }
        let phent = elf.header.e_phentsize;
        let phnum = elf.header.e_phnum;
        if phent != PROGRAM_SIZE || phnum == 0 || phnum > 128 {
            return Err(format!(
                "unsupported ELF program table: phent={phent} phnum={phnum}"
            ));
        }
        let table_bytes = u64::from(phnum) * u64::from(PROGRAM_SIZE);
        let table_end = elf
            .header
            .e_phoff
            .checked_add(table_bytes)
            .ok_or_else(|| "ELF program table overflows".to_string())?;
        let mut segments = Vec::new();
        let mut phdr = None;
        for (index, program) in elf.program_headers.iter().enumerate() {
            match program.p_type {
                PT_INTERP => {}
                PT_PHDR => phdr = Some(program.p_vaddr),
                PT_LOAD => {
                    if program.p_filesz > program.p_memsz
                        || program.p_vaddr.checked_add(program.p_memsz).is_none()
                        || (program.p_align > 1 && !program.p_align.is_power_of_two())
                        || program.p_vaddr % 4096 != program.p_offset % 4096
                    {
                        return Err(format!("invalid PT_LOAD at program index {index}"));
                    }
                    let file_range = program.file_range();
                    if file_range.start > file_range.end || file_range.end > bytes.len() {
                        return Err(format!("PT_LOAD file range exceeds file at index {index}"));
                    }
                    segments.push(LoadSegment {
                        offset: program.p_offset,
                        vaddr: program.p_vaddr,
                        filesz: program.p_filesz,
                        memsz: program.p_memsz,
                        flags: program.p_flags,
                        align: program.p_align,
                    });
                }
                _ => {}
            }
        }
        if segments.is_empty() {
            return Err("x64 ELF has no PT_LOAD".into());
        }
        let phdr = match phdr {
            Some(address) => address,
            None => segments
                .iter()
                .find(|segment| {
                    segment.offset == 0
                        && segment.filesz >= table_end
                        && segment.vaddr.checked_add(elf.header.e_phoff).is_some()
                })
                .map(|segment| segment.vaddr + elf.header.e_phoff)
                .ok_or_else(|| "cannot derive AT_PHDR from PT_LOAD".to_string())?,
        };
        let symbols = elf
            .dynsyms
            .iter()
            .enumerate()
            .map(|(index, symbol)| {
                let name = elf
                    .dynstrtab
                    .get_at(symbol.st_name)
                    .ok_or_else(|| format!("invalid dynamic symbol name at index {index}"))?;
                Ok(DynamicSymbol {
                    name: name.to_owned(),
                    value: symbol.st_value,
                    section: symbol.st_shndx,
                    bind: symbol.st_bind(),
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        if elf.dynrels.iter().next().is_some() {
            return Err("x86_64 REL relocations are not supported; expected RELA".into());
        }
        let relocations = elf
            .dynrelas
            .iter()
            .chain(elf.pltrelocs.iter())
            .map(|relocation| {
                Ok(DynamicRelocation {
                    offset: relocation.r_offset,
                    addend: relocation.r_addend.ok_or_else(|| {
                        format!("missing RELA addend at {:#x}", relocation.r_offset)
                    })?,
                    symbol: relocation.r_sym,
                    kind: relocation.r_type,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(Self {
            kind: elf.header.e_type,
            entry: elf.entry,
            phdr,
            phent,
            phnum,
            segments,
            symbols,
            relocations,
        })
    }

    pub fn relocation_value(
        &self,
        relocation: &DynamicRelocation,
        bias: u64,
        resolve: impl Fn(&str) -> Option<u64>,
    ) -> Result<RelocationValue, String> {
        match relocation.kind {
            R_X86_64_NONE => Ok(RelocationValue::None),
            R_X86_64_RELATIVE => Ok(RelocationValue::Absolute(Self::add_signed(
                bias,
                relocation.addend,
            )?)),
            R_X86_64_GLOB_DAT | R_X86_64_JUMP_SLOT => Ok(RelocationValue::Absolute(
                self.symbol_value(relocation.symbol, bias, &resolve)?,
            )),
            R_X86_64_64 => {
                let symbol = self.symbol_value(relocation.symbol, bias, &resolve)?;
                Ok(RelocationValue::Absolute(Self::add_signed(
                    symbol,
                    relocation.addend,
                )?))
            }
            R_X86_64_PC32 => {
                let symbol = self.symbol_value(relocation.symbol, bias, &resolve)?;
                let place = relocation
                    .offset
                    .checked_add(bias)
                    .ok_or("PC32 relocation place overflows")?;
                let value = i128::from(symbol) + i128::from(relocation.addend) - i128::from(place);
                let value = i32::try_from(value).map_err(|_| {
                    format!(
                        "PC32 relocation overflows at {:#x}: symbol={symbol:#x} place={place:#x} addend={}",
                        relocation.offset, relocation.addend
                    )
                })?;
                Ok(RelocationValue::Relative(value))
            }
            kind => Err(format!(
                "unsupported x86_64 relocation type={kind} offset={:#x} symbol={}",
                relocation.offset, relocation.symbol
            )),
        }
    }

    fn symbol_value(
        &self,
        index: usize,
        bias: u64,
        resolve: &impl Fn(&str) -> Option<u64>,
    ) -> Result<u64, String> {
        if index == 0 {
            return Ok(0);
        }
        let symbol = self
            .symbols
            .get(index)
            .ok_or_else(|| format!("dynamic symbol index {index} is out of range"))?;
        if symbol.section == SHN_UNDEF as usize {
            if let Some(address) = resolve(&symbol.name) {
                return Ok(address);
            }
            if symbol.bind == STB_WEAK {
                return Ok(0);
            }
            return Err(format!(
                "unresolved dynamic symbol index={index} name={:?}",
                symbol.name
            ));
        }
        if symbol.section == SHN_ABS as usize {
            Ok(symbol.value)
        } else {
            symbol.value.checked_add(bias).ok_or_else(|| {
                format!(
                    "dynamic symbol address overflows: index={index} name={:?}",
                    symbol.name
                )
            })
        }
    }

    fn add_signed(base: u64, addend: i64) -> Result<u64, String> {
        u64::try_from(i128::from(base) + i128::from(addend))
            .map_err(|_| format!("relocation overflows: base={base:#x} addend={addend}"))
    }

    pub fn span(&self) -> Result<(u64, u64, u64), String> {
        let mut first = u64::MAX;
        let mut last = 0;
        let mut alignment = 4096;
        for segment in &self.segments {
            first = first.min(Self::align_down(segment.vaddr));
            last = last.max(Self::align_up(segment.vaddr + segment.memsz)?);
            alignment = alignment.max(segment.align);
        }
        if first >= last {
            return Err("ELF load span is empty".into());
        }
        Ok((first, last, alignment))
    }

    pub fn align_down(value: u64) -> u64 {
        value & !4095
    }

    pub fn align_up(value: u64) -> Result<u64, String> {
        value
            .checked_add(4095)
            .map(Self::align_down)
            .ok_or_else(|| format!("page alignment overflows at {value:#x}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(kind: u32) -> Vec<u8> {
        let mut bytes = vec![0u8; 4096];
        bytes[..8].copy_from_slice(b"\x7fELF\x02\x01\x01\x00");
        bytes[16..18].copy_from_slice(&2u16.to_le_bytes());
        bytes[18..20].copy_from_slice(&EM_X86_64.to_le_bytes());
        bytes[20..24].copy_from_slice(&1u32.to_le_bytes());
        bytes[24..32].copy_from_slice(&0x401000u64.to_le_bytes());
        bytes[32..40].copy_from_slice(&64u64.to_le_bytes());
        bytes[52..54].copy_from_slice(&64u16.to_le_bytes());
        bytes[54..56].copy_from_slice(&56u16.to_le_bytes());
        bytes[56..58].copy_from_slice(&1u16.to_le_bytes());
        bytes[64..68].copy_from_slice(&kind.to_le_bytes());
        bytes[68..72].copy_from_slice(&5u32.to_le_bytes());
        if kind == PT_LOAD {
            bytes[80..88].copy_from_slice(&0x400000u64.to_le_bytes());
            bytes[96..104].copy_from_slice(&4096u64.to_le_bytes());
            bytes[104..112].copy_from_slice(&8192u64.to_le_bytes());
            bytes[112..120].copy_from_slice(&4096u64.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn static_exec_derives_program_headers_and_load_ranges() {
        let image = Image::parse(&image(PT_LOAD)).unwrap();
        assert_eq!(image.entry, 0x401000);
        assert_eq!(image.phdr, 0x400040);
        assert_eq!(image.phent, 56);
        assert_eq!(image.phnum, 1);
        assert_eq!(image.segments.len(), 1);
        let segment = &image.segments[0];
        assert_eq!(
            (segment.vaddr, segment.filesz, segment.memsz),
            (0x400000, 4096, 8192)
        );
        assert_eq!(segment.flags, 5);
        assert_eq!(image.span().unwrap(), (0x400000, 0x402000, 4096));
        assert_eq!(Image::align_down(0x4123), 0x4000);
        assert_eq!(Image::align_up(0x4123), Ok(0x5000));
    }

    #[test]
    fn dynamic_kind_is_preserved_without_loading_an_interpreter() {
        let mut input = image(PT_LOAD);
        input[56..58].copy_from_slice(&2u16.to_le_bytes());
        input[120..124].copy_from_slice(&PT_INTERP.to_le_bytes());
        input[128..136].copy_from_slice(&0x200u64.to_le_bytes());
        input[136..144].copy_from_slice(&0x400000u64.to_le_bytes());
        input[152..160].copy_from_slice(&7u64.to_le_bytes());
        input[160..168].copy_from_slice(&7u64.to_le_bytes());
        input[168..176].copy_from_slice(&0x1000u64.to_le_bytes());
        input[0x200..0x207].copy_from_slice(b"/ld.so\0");
        let dynamic = Image::parse(&input).unwrap();
        assert_eq!(dynamic.kind, ET_EXEC);
        let mut pie = image(PT_LOAD);
        pie[16..18].copy_from_slice(&3u16.to_le_bytes());
        let dynamic = Image::parse(&pie).unwrap();
        assert_eq!(dynamic.kind, ET_DYN);
        assert!(dynamic.symbols.is_empty());
        assert!(dynamic.relocations.is_empty());
    }

    #[test]
    fn relocation_values_distinguish_local_external_weak_and_pc32() {
        let image = Image {
            kind: ET_DYN,
            entry: 0,
            phdr: 0,
            phent: PROGRAM_SIZE,
            phnum: 1,
            segments: Vec::new(),
            symbols: vec![
                DynamicSymbol {
                    name: String::new(),
                    value: 0,
                    section: SHN_UNDEF as usize,
                    bind: 0,
                },
                DynamicSymbol {
                    name: "write".into(),
                    value: 0,
                    section: SHN_UNDEF as usize,
                    bind: 1,
                },
                DynamicSymbol {
                    name: "local".into(),
                    value: 0x1200,
                    section: 1,
                    bind: 1,
                },
                DynamicSymbol {
                    name: "weak".into(),
                    value: 0,
                    section: SHN_UNDEF as usize,
                    bind: STB_WEAK,
                },
            ],
            relocations: Vec::new(),
        };
        let relocation = |kind, symbol, offset, addend| DynamicRelocation {
            kind,
            symbol,
            offset,
            addend,
        };
        let external = |name: &str| (name == "write").then_some(0x4000_0010);
        assert_eq!(
            image.relocation_value(
                &relocation(R_X86_64_JUMP_SLOT, 1, 0x3000, 0),
                0x400000,
                external
            ),
            Ok(RelocationValue::Absolute(0x4000_0010))
        );
        assert_eq!(
            image.relocation_value(
                &relocation(R_X86_64_RELATIVE, 0, 0x3000, 0x234),
                0x400000,
                external
            ),
            Ok(RelocationValue::Absolute(0x400234))
        );
        assert_eq!(
            image.relocation_value(&relocation(R_X86_64_64, 2, 0x3000, 4), 0x400000, external),
            Ok(RelocationValue::Absolute(0x401204))
        );
        assert_eq!(
            image.relocation_value(
                &relocation(R_X86_64_PC32, 2, 0x3000, -4),
                0x400000,
                external
            ),
            Ok(RelocationValue::Relative(0x1200 - 0x3000 - 4))
        );
        assert_eq!(
            image.relocation_value(
                &relocation(R_X86_64_GLOB_DAT, 3, 0x3000, 0),
                0x400000,
                external
            ),
            Ok(RelocationValue::Absolute(0))
        );
        assert!(
            image
                .relocation_value(
                    &relocation(R_X86_64_GLOB_DAT, 1, 0x3000, 0),
                    0x400000,
                    |_| None
                )
                .is_err()
        );
    }

    #[test]
    fn truncated_tables_are_not_accepted() {
        let error = Image::parse(&image(PT_LOAD)[..96]).unwrap_err();
        assert!(!error.is_empty(), "parser must report truncated input");
    }
}
