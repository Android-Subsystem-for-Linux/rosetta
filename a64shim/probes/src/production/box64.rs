//! 原版 Box64 发射码的原生与产品 Engine 对照。
use super::{CODE, GuestImage, Harness, STACK, SYSCALL, image_difference};
use rustix::fs::ftruncate;
use std::{
    os::{fd::AsRawFd, unix::fs::FileExt},
    sync::Arc,
    time::Instant,
};

/// Box64 原始发射码的独立对照；ELF 只来自测试提取器，不接入产品装载路径。
pub(super) struct Box64Performance {
    harness: Harness,
    mappings: Vec<(usize, usize)>,
    code_length: usize,
    warmups: usize,
    data: Vec<u8>,
    data_offset: u64,
    data_address: u64,
}
impl Drop for Box64Performance {
    fn drop(&mut self) {
        for (address, length) in &self.mappings {
            unsafe { libc::munmap(*address as *mut libc::c_void, *length) };
        }
    }
}
impl Box64Performance {
    fn number(bytes: &[u8], offset: usize, size: usize) -> Result<u64, String> {
        let source = bytes.get(offset..offset + size).ok_or("ELF 字段越界")?;
        let mut value = [0_u8; 8];
        value[..size].copy_from_slice(source);
        Ok(u64::from_le_bytes(value))
    }

    fn load(path: &str) -> Result<Self, String> {
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        if bytes.get(..6) != Some(b"\x7fELF\x02\x01")
            || Self::number(&bytes, 16, 2)? != 2
            || Self::number(&bytes, 18, 2)? != 183
            || Self::number(&bytes, 24, 8)? != CODE
            || Self::number(&bytes, 54, 2)? != 56
            || Self::number(&bytes, 56, 2)? != 2
        {
            return Err("输入须为提取器生成的双段 ARM64 ET_EXEC".into());
        }
        let harness = Harness::create(None)?;
        ftruncate(&harness.file, 64 << 20).map_err(|e| e.to_string())?;
        let mut result = Self {
            harness,
            mappings: Vec::new(),
            code_length: 0,
            warmups: 0,
            data: Vec::new(),
            data_offset: 0,
            data_address: 0,
        };
        let phoff = Self::number(&bytes, 32, 8)? as usize;
        for index in 0..2 {
            let header = phoff + index * 56;
            let address = Self::number(&bytes, header + 16, 8)?;
            let offset = Self::number(&bytes, header + 8, 8)? as usize;
            let size = Self::number(&bytes, header + 32, 8)? as usize;
            let memory = Self::number(&bytes, header + 40, 8)? as usize;
            let flags = Self::number(&bytes, header + 4, 4)?;
            if Self::number(&bytes, header, 4)? != 1
                || size != memory
                || size > 10 << 20
                || address != [CODE, 0x1000000][index]
                || flags != [5, 6][index]
                || !size.is_multiple_of(4)
            {
                return Err("提取 ELF 段布局不合法".into());
            }
            let source = bytes.get(offset..offset + size).ok_or("ELF 段越界")?;
            let file_offset = (32 << 20) + index as u64 * (16 << 20);
            let mut payload = source.to_vec();
            if index == 0 {
                result.code_length = size;
                payload.extend_from_slice(&0xd4000001_u32.to_le_bytes());
            } else {
                result.data = payload.clone();
                result.data_offset = file_offset;
                result.data_address = address;
            }
            let length = payload.len().next_multiple_of(4096);
            result
                .harness
                .file
                .write_all_at(&payload, file_offset)
                .map_err(|e| e.to_string())?;
            result
                .harness
                .map(address, length as u64, [5, 3][index], file_offset)?;
            let pointer = unsafe {
                libc::mmap(
                    address as *mut libc::c_void,
                    length,
                    if index == 0 {
                        libc::PROT_READ | libc::PROT_EXEC
                    } else {
                        libc::PROT_READ | libc::PROT_WRITE
                    },
                    // 只提供地址提示，随后严格核对；不覆盖已有原生映射。
                    libc::MAP_SHARED,
                    result.harness.file.as_raw_fd(),
                    file_offset as libc::off_t,
                )
            };
            if pointer == libc::MAP_FAILED {
                return Err(std::io::Error::last_os_error().to_string());
            }
            result.mappings.push((pointer as usize, length));
            if pointer as u64 != address {
                return Err("原生固定映射地址不符".into());
            }
        }
        Ok(result)
    }

    fn measure(
        &self,
        input: &GuestImage,
        native: bool,
        expected: u64,
    ) -> Result<(u64, u64, Vec<u8>), String> {
        self.harness
            .file
            .write_all_at(&self.data, self.data_offset)
            .map_err(|e| e.to_string())?;
        let tid = if native {
            unsafe { libc::gettid() }
        } else {
            self.harness.tids[1]
        };
        let before = Harness::cpu_ns(tid)?;
        let start = Instant::now();
        let (checksum, actual, ns) = if native {
            let function: unsafe extern "C" fn() -> u64 =
                unsafe { core::mem::transmute(CODE as usize) };
            let checksum = unsafe { function() };
            let ns = start.elapsed().as_nanos() as u64;
            (checksum, None, ns)
        } else {
            let (state, image, info) = self.harness.run(input);
            let ns = start.elapsed().as_nanos() as u64;
            if state != SYSCALL {
                return Err(format!(
                    "Box64 原码未到终止标记: state={state}, pc={:#x}, signal={:?}",
                    image.pc,
                    &info[..24]
                ));
            }
            (image.regs[0], Some(image), ns)
        };
        let cpu_ns = Harness::cpu_ns(tid)? - before;
        if checksum != expected {
            return Err(format!(
                "Box64 原码 checksum={checksum}, expected={expected}, native={native}"
            ));
        }
        if let Some(actual) = actual {
            let mut wanted = input.clone();
            wanted.pc = input.regs[30] + 4;
            wanted.regs[0] = expected;
            wanted.pstate = 0x60000000;
            if actual.regs != wanted.regs || !actual.can_resume_same(&wanted) {
                return Err(format!(
                    "Box64 原码现场: {}",
                    image_difference(&actual, &wanted)
                ));
            }
        }
        let mut output = vec![0; self.data.len()];
        self.harness
            .file
            .read_exact_at(&mut output, self.data_offset)
            .map_err(|e| e.to_string())?;
        Ok((ns, cpu_ns, output))
    }

    pub(super) fn run(path: &str, cpu: usize, passes: usize, expected: u64) -> Result<(), String> {
        if !(4..=100).contains(&passes) {
            return Err("轮次须在4..=100".into());
        }
        Harness::pin(cpu, 0)?;
        let mut fixture = Self::load(path)?;
        Harness::pin(cpu, fixture.harness.tids[1])?;
        let mut input = GuestImage {
            pc: CODE,
            sp: STACK + 4096,
            tpidr: 0x123456789abc,
            pstate: 0xa0000000,
            ..Default::default()
        };
        for (i, reg) in input.regs.iter_mut().enumerate() {
            *reg = 0xa000 + i as u64;
        }
        for (i, vector) in input.vectors.iter_mut().enumerate() {
            *vector = [i as u8 + 1; 16];
        }
        input.regs[30] = CODE + fixture.code_length as u64;
        let mut records = Vec::new();
        let mut native_output: Option<Vec<u8>> = None;
        let mut previous = Vec::new();
        let mut stable_batches = 0;
        let mut ready = false;
        for pass in 0..=320 {
            let phase = if pass == 0 { "first" } else { "warmup" };
            for native in if pass % 2 == 0 {
                [true, false]
            } else {
                [false, true]
            } {
                let (ns, cpu_ns, output) = fixture.measure(&input, native, expected)?;
                if let Some(wanted) = &native_output {
                    if &output != wanted {
                        let at = output.iter().zip(wanted).position(|(a, b)| a != b).unwrap();
                        return Err(format!(
                            "Box64 原码数据页不一致: native={native}, address={:#x}, got={}, expected={}",
                            fixture.data_address + at as u64,
                            output[at],
                            wanted[at]
                        ));
                    }
                } else {
                    native_output = Some(output);
                }
                if phase != "warmup" {
                    records.push(format!("{{\"suite\":\"box64_isolated\",\"phase\":\"{phase}\",\"side\":\"{}\",\"cpu\":{cpu},\"pass\":{pass},\"ns\":{ns},\"cpu_ns\":{cpu_ns},\"checksum\":{expected}}}", if native { "native" } else { "engine" }));
                }
            }
            let current = fixture.harness.engine.probe_blocks();
            if previous.len() == current.len()
                && previous
                    .iter()
                    .all(|old| current.iter().any(|new| Arc::ptr_eq(old, new)))
            {
                stable_batches += 1;
            } else {
                stable_batches = 0;
            }
            previous = current;
            // 输入每批完全重置。连续64批无任何入口契约的版本变化，
            // 才能排除每批仅触发一次的有限采样或区域失配计数。
            if pass >= 24 && stable_batches >= 64 {
                fixture.warmups = pass;
                if std::env::var_os("A64SHIM_PROBE_PROFILE_WAIT").is_some() {
                    eprintln!(
                        "PROFILE_READY {} {} {}",
                        unsafe { libc::getpid() },
                        unsafe { libc::gettid() },
                        fixture.harness.tids[1]
                    );
                    let mut token = [0_u8];
                    std::io::Read::read_exact(&mut std::io::stdin(), &mut token)
                        .map_err(|e| e.to_string())?;
                    if token != *b"G" {
                        return Err("性能采样门控只接受G".into());
                    }
                }
                fixture.steady(
                    &input,
                    passes,
                    cpu,
                    &mut records,
                    native_output.as_ref().unwrap(),
                    expected,
                )?;
                ready = true;
                break;
            }
        }
        if !ready {
            return Err("Box64全部入口契约未在320批内稳定".into());
        }
        for line in records {
            println!("{line}");
        }
        Ok(())
    }

    fn steady(
        &self,
        input: &GuestImage,
        passes: usize,
        cpu: usize,
        records: &mut Vec<String>,
        output: &[u8],
        expected: u64,
    ) -> Result<(), String> {
        let blocks = self.harness.engine.probe_blocks();
        let words: usize = blocks.iter().map(|block| block.emission.code.len()).sum();
        let profiling = blocks
            .iter()
            .filter(|block| block.emission.tier == a64shim::translate::CodeTier::Profiling)
            .count();
        let regions = blocks
            .iter()
            .filter(|block| block.emission.tier == a64shim::translate::CodeTier::Region)
            .count();
        for pass in 0..passes {
            for native in if pass % 2 == 0 {
                [false, true]
            } else {
                [true, false]
            } {
                let (ns, cpu_ns, actual) = self.measure(input, native, expected)?;
                if actual != output {
                    return Err("Box64 稳态数据页变化".into());
                }
                records.push(format!("{{\"suite\":\"box64_isolated\",\"phase\":\"steady\",\"side\":\"{}\",\"cpu\":{cpu},\"pass\":{pass},\"ns\":{ns},\"cpu_ns\":{cpu_ns},\"checksum\":{expected}}}",if native {"native"}else{"engine"}));
            }
        }
        let current = self.harness.engine.probe_blocks();
        if blocks.len() != current.len()
            || blocks
                .iter()
                .any(|old| !current.iter().any(|new| Arc::ptr_eq(old, new)))
        {
            return Err("Box64 测量期间非canonical入口版本变化".into());
        }
        if let Some(directory) = std::env::var_os("A64SHIM_PROBE_EMISSIONS") {
            let directory = std::path::PathBuf::from(directory);
            std::fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
            let mut mapping = String::new();
            for block in &blocks {
                let emission = &block.emission;
                let name = format!("{:x}-c{}", emission.guest_pc.0, emission.entry.id.0);
                let mut assembly = String::from(".text\n.global emitted\nemitted:\n");
                for word in &emission.code {
                    assembly.push_str(&format!(".inst {word:#010x}\n"));
                }
                std::fs::write(directory.join(format!("{name}.S")), assembly)
                    .map_err(|e| e.to_string())?;
                std::fs::write(
                    directory.join(format!("{name}.txt")),
                    format!("{emission:#?}"),
                )
                .map_err(|e| e.to_string())?;
                let mut native = vec![0_u8; emission.code.len() * 4];
                let read = a64shim::runtime::sys::native_bytes(block.address(), &mut native)
                    .map_err(|e| e.to_string())?;
                if read != native.len() {
                    return Err("发布代码诊断发生短读".into());
                }
                let mut native_assembly = String::from(".text\n.global published\npublished:\n");
                for word in native.as_chunks::<4>().0 {
                    native_assembly
                        .push_str(&format!(".inst {:#010x}\n", u32::from_le_bytes(*word)));
                }
                std::fs::write(directory.join(format!("{name}.native.S")), native_assembly)
                    .map_err(|e| e.to_string())?;
                mapping.push_str(&format!(
                    "{:x} {:x} dbt_g{}_c{}\n",
                    block.address().0,
                    native.len(),
                    emission.guest_pc.0,
                    emission.entry.id.0
                ));
            }
            std::fs::write(directory.join("native.map"), mapping).map_err(|e| e.to_string())?;
        }
        records.push(format!("{{\"suite\":\"box64_isolated_metadata\",\"cpu\":{cpu},\"source_bytes\":{},\"indexed_bytes\":{},\"entries\":{},\"warmups\":{},\"stable_batches\":64,\"contract_scope\":\"all\",\"profiling_entries\":{profiling},\"region_entries\":{regions},\"native_tid\":{},\"engine_tid\":{},\"debug_assertions\":{},\"verified_data_bytes\":{},\"stable\":true}}",self.code_length,words*4,blocks.len(),self.warmups,unsafe{libc::gettid()},self.harness.tids[1],cfg!(debug_assertions),self.data.len()));
        Ok(())
    }
}
