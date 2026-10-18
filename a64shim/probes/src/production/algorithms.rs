//! 产品 Engine 与原生 ARM64 的同代码算法对照。
use super::{CODE, DATA, GuestImage, Harness, STACK, SYSCALL};
use rustix::fs::ftruncate;
use std::{
    os::{fd::AsRawFd, unix::fs::FileExt},
    sync::Arc,
    time::Instant,
};

core::arch::global_asm!(
    r#"
    .text

    .p2align 4
    .global shim_bench_call_stack
    .type shim_bench_call_stack,%function
shim_bench_call_stack:
    stp x19, x20, [sp, #-32]!
    stp x29, x30, [sp, #16]
    mov x19, sp
    mov x20, x0
    mov x0, x1
    mov x1, x2
    mov x2, x3
    mov sp, x4
    blr x20
    mov sp, x19
    ldp x29, x30, [sp, #16]
    ldp x19, x20, [sp], #32
    ret
    .size shim_bench_call_stack, .-shim_bench_call_stack

    .macro shim_algorithm_driver target
        stp x29, x30, [sp, #-64]!
        stp x19, x20, [sp, #16]
        stp x21, x22, [sp, #32]
        mov x29, sp
        mov x19, x0
        mov x20, x1
        mov x21, x2
        mov x22, xzr
    9:
        mov x0, x19
        mov x1, x20
        bl \target
        add x22, x22, x0
        subs x21, x21, #1
        b.ne 9b
        mov x0, x22
        ldp x19, x20, [sp, #16]
        ldp x21, x22, [sp, #32]
        ldp x29, x30, [sp], #64
        ret
    .endm
    .p2align 4
    .global shim_bench_empty
    .type shim_bench_empty,%function
shim_bench_empty:
    mov x0, #0
    ret
    .global shim_bench_empty_end
shim_bench_empty_end:
    .size shim_bench_empty, .-shim_bench_empty

    .p2align 4
    .global shim_bench_tree
    .type shim_bench_tree,%function
shim_bench_tree:
    stp x29, x30, [sp, #-64]!
    stp x19, x20, [sp, #16]
    stp x21, x22, [sp, #32]
    mov x29, sp
    mov x19, x0
    mov x20, x1
    mov x21, x2
    mov x22, xzr
1:
    mov x0, x19
    mov x1, x20
    mov x2, xzr
    bl 2f
    add x22, x22, x0
    subs x21, x21, #1
    b.ne 1b
    mov x0, x22
    ldp x19, x20, [sp, #16]
    ldp x21, x22, [sp, #32]
    ldp x29, x30, [sp], #64
    ret
2:
    // a64bench::traverse 的完整140字节；直接BL相对位置不变。
    .inst 0xa9bc7bfd,0xa9015ff8,0xa90257f6,0xa9034ff4,0x910003fd,0xeb01005f,0x540002c2
    .inst 0xaa0203f4,0xaa0103f3,0xaa0003f5,0xaa1f03f6,0x52800317,0x9b175688,0xaa1503e0
    .inst 0xaa1303e1,0xa9400918,0xf9400914,0x97ffffef,0x8b160308,0xeb13029f,0x8b000116
    .inst 0x54fffee3,0xaa1603e0,0xa9434ff4,0xa94257f6,0xa9415ff8,0xa8c47bfd,0xd65f03c0
    .inst 0xaa1f03f6,0xaa1603e0,0xa9434ff4,0xa94257f6,0xa9415ff8,0xa8c47bfd,0xd65f03c0
    .global shim_bench_tree_end
shim_bench_tree_end:
    .size shim_bench_tree, .-shim_bench_tree

    .p2align 4
    .global shim_bench_walk
    .type shim_bench_walk,%function
shim_bench_walk:
    shim_algorithm_driver 7f
7:
    mov x3, xzr
    mov x4, xzr
    mov x5, x1
    mov x7, #24
3:
    madd x6, x3, x7, x0
    ldp x8, x3, [x6]
    add x4, x4, x8
    subs x5, x5, #1
    b.ne 3b
    mov x0, x4
    ret
    .global shim_bench_walk_end
shim_bench_walk_end:
    .size shim_bench_walk, .-shim_bench_walk

    .p2align 4
    .global shim_bench_quad
    .type shim_bench_quad,%function
shim_bench_quad:
    shim_algorithm_driver 8f
8:
    mov x3, #0
    mov x4, #1
    mov x5, #2
    mov x6, #3
    mov x7, #24
    mov x10, xzr
    mov x12, x1
6:
    madd x8, x3, x7, x0
    ldp x9, x3, [x8]
    add x10, x10, x9
    madd x8, x4, x7, x0
    ldp x9, x4, [x8]
    add x10, x10, x9
    madd x8, x5, x7, x0
    ldp x9, x5, [x8]
    add x10, x10, x9
    madd x8, x6, x7, x0
    ldp x9, x6, [x8]
    add x10, x10, x9
    subs x12, x12, #1
    b.ne 6b
    mov x0, x10
    ret
    .global shim_bench_quad_end
shim_bench_quad_end:
    .size shim_bench_quad, .-shim_bench_quad

    .p2align 4
    .global shim_bench_scan
    .type shim_bench_scan,%function
shim_bench_scan:
    shim_algorithm_driver 4f
4:
    mov x3, xzr
    mov x5, x0
    mov x6, x1
5:
    ldr x7, [x5], #24
    add x3, x3, x7
    subs x6, x6, #1
    b.ne 5b
    mov x0, x3
    ret
    .global shim_bench_scan_end
shim_bench_scan_end:
    .size shim_bench_scan, .-shim_bench_scan
    .p2align 4
    .global shim_bench_stride
    .type shim_bench_stride,%function
shim_bench_stride:
    shim_algorithm_driver 10f
10:
    mov x3, xzr
    mov x4, #24
    mov x5, x0
    mov x6, x1
11:
    ldr x7, [x5]
    add x5, x5, x4
    add x3, x3, x7
    subs x6, x6, #1
    b.ne 11b
    mov x0, x3
    ret
    .global shim_bench_stride_end
shim_bench_stride_end:
    .size shim_bench_stride, .-shim_bench_stride
    "#
);

struct NativeCode {
    address: usize,
    length: usize,
}
impl Drop for NativeCode {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.address as *mut libc::c_void, self.length);
        }
    }
}
impl NativeCode {
    fn new(
        harness: &Harness,
        source: &[u8],
        source_pc: u64,
        address: usize,
    ) -> Result<Self, String> {
        use a64shim::isa::{self, Action, Branch};
        for (index, bytes) in source.as_chunks::<4>().0.iter().enumerate() {
            let word = u32::from_le_bytes(*bytes);
            let target = match isa::decode(word, source_pc + index as u64 * 4).action {
                Action::PcRelative { .. } | Action::Literal { .. } => {
                    return Err("native clone needs a relocation".into());
                }
                Action::Branch(
                    Branch::Direct { target, .. }
                    | Branch::Condition { target, .. }
                    | Branch::Compare { target, .. }
                    | Branch::Test { target, .. },
                ) => Some(target),
                Action::Branch(Branch::Indirect {
                    returning: true, ..
                }) => None,
                Action::Branch(_) => {
                    return Err("native clone has an unverified dynamic branch".into());
                }
                _ => None,
            };
            if target.is_some_and(|target| {
                target < source_pc || target >= source_pc + source.len() as u64
            }) {
                return Err("native clone has an external branch".into());
            }
        }
        if address < 0x10000 || !address.is_multiple_of(4096) {
            return Err("native clone hint must be page aligned".into());
        }
        let length = source.len().next_multiple_of(4096);
        let ptr = unsafe {
            libc::mmap(
                address as *mut libc::c_void,
                length,
                libc::PROT_READ | libc::PROT_EXEC,
                libc::MAP_SHARED,
                harness.file.as_raw_fd(),
                super::CODE_FILE as libc::off_t,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let result = Self {
            address: ptr as usize,
            length,
        };
        if result.address != address {
            return Err("native code hint was not available".into());
        }
        Ok(result)
    }
}

struct AlgorithmKernel {
    name: &'static str,
    function: unsafe extern "C" fn(*const u64, usize, usize) -> u64,
    end: *const u8,
    clobbered: u32,
}

struct AlgorithmSample {
    kernel: &'static str,
    side: &'static str,
    phase: &'static str,
    nodes: usize,
    repeats: usize,
    pass: usize,
    ns: u64,
    cpu_ns: u64,
    checksum: u64,
}

/// 原生和 Engine 使用同一段真实机器码及同一 memfd 数据页。每批只有
/// 终止标记 SVC，不接入 Sentry；计时立即结束，再校验和检查发射版本。
pub(super) struct AlgorithmPerformance;
impl AlgorithmPerformance {
    const FILE_OFFSET: u64 = 32 << 20;

    fn kernels() -> [AlgorithmKernel; 6] {
        unsafe extern "C" {
            fn shim_bench_empty(data: *const u64, count: usize, repeats: usize) -> u64;
            fn shim_bench_tree(data: *const u64, count: usize, repeats: usize) -> u64;
            fn shim_bench_walk(data: *const u64, count: usize, repeats: usize) -> u64;
            fn shim_bench_quad(data: *const u64, count: usize, repeats: usize) -> u64;
            fn shim_bench_scan(data: *const u64, count: usize, repeats: usize) -> u64;
            fn shim_bench_stride(data: *const u64, count: usize, repeats: usize) -> u64;
            static shim_bench_stride_end: u8;
            static shim_bench_empty_end: u8;
            static shim_bench_tree_end: u8;
            static shim_bench_walk_end: u8;
            static shim_bench_quad_end: u8;
            static shim_bench_scan_end: u8;
        }
        [
            AlgorithmKernel {
                name: "empty",
                function: shim_bench_empty,
                end: &raw const shim_bench_empty_end,
                clobbered: 1,
            },
            AlgorithmKernel {
                name: "recursive_tree",
                function: shim_bench_tree,
                end: &raw const shim_bench_tree_end,
                clobbered: (1 << 0) | (1 << 1) | (1 << 2) | (1 << 8),
            },
            AlgorithmKernel {
                name: "pointer_walk",
                function: shim_bench_walk,
                end: &raw const shim_bench_walk_end,
                clobbered: 1 | (0b11_1111 << 3),
            },
            AlgorithmKernel {
                name: "pointer_quad",
                function: shim_bench_quad,
                end: &raw const shim_bench_quad_end,
                clobbered: 1 | (0xff << 3) | (1 << 12),
            },
            AlgorithmKernel {
                name: "register_stride",
                function: shim_bench_stride,
                end: &raw const shim_bench_stride_end,
                clobbered: 1 | (0b11111 << 3),
            },
            AlgorithmKernel {
                name: "linear_scan",
                function: shim_bench_scan,
                end: &raw const shim_bench_scan_end,
                clobbered: 1 | (1 << 3) | (0b111 << 5),
            },
        ]
    }

    fn measure(
        kernel: &AlgorithmKernel,
        harness: &Harness,
        input: &GuestImage,
        native: bool,
        native_function: unsafe extern "C" fn(*const u64, usize, usize) -> u64,
    ) -> Result<(u64, u64, u64), String> {
        let tid = if native {
            unsafe { libc::gettid() }
        } else {
            harness.tids[1]
        };
        // Both paths use the same physical and virtual data/stack pages.
        // Reset before timing; a native C ABI trampoline keeps host frames out
        // of the measured kernel's guest-stack address range.
        harness
            .file
            .write_all_at(&[0_u8; 4096], super::STACK_FILE)
            .map_err(|e| e.to_string())?;
        let (window, _) = harness.engine.probe_window();
        let before = Harness::cpu_ns(tid)?;
        let start = Instant::now();
        let (sum, image, state, ns) = if native {
            let sum = unsafe {
                unsafe extern "C" {
                    fn shim_bench_call_stack(
                        function: unsafe extern "C" fn(*const u64, usize, usize) -> u64,
                        data: *const u64,
                        count: usize,
                        repeats: usize,
                        stack: usize,
                    ) -> u64;
                }
                shim_bench_call_stack(
                    native_function,
                    (window.0 + DATA) as *const u64,
                    input.regs[1] as usize,
                    input.regs[2] as usize,
                    (window.0 + input.sp) as usize,
                )
            };
            let ns = start.elapsed().as_nanos() as u64;
            (sum, None, SYSCALL, ns)
        } else {
            let (state, actual, _) = harness.run(input);
            let ns = start.elapsed().as_nanos() as u64;
            (actual.regs[0], Some(actual), state, ns)
        };
        let cpu_ns = Harness::cpu_ns(tid)? - before;
        // 后续所有检查和 Arc/发射物访问均在计时停止之后。
        if state != SYSCALL {
            return Err(format!("{} 未到达终止标记，state={state}", kernel.name));
        }
        if let Some(actual) = image
            && (actual.pc != input.regs[30] + 4
                || actual.sp != input.sp
                || actual
                    .regs
                    .iter()
                    .zip(&input.regs)
                    .enumerate()
                    .any(|(i, (a, b))| kernel.clobbered & (1 << i) == 0 && a != b)
                || actual.pstate & 0xf0000000
                    != if kernel.name == "empty" {
                        input.pstate & 0xf0000000
                    } else {
                        0x60000000
                    }
                || actual.vectors != input.vectors
                || actual.tpidr != input.tpidr
                || actual.fpcr != input.fpcr
                || actual.fpsr != input.fpsr)
        {
            return Err(format!("{} 改变了应保留的 guest 现场", kernel.name));
        }
        Ok((ns, cpu_ns, sum))
    }

    pub(super) fn run(cpu: usize, passes: usize) -> Result<(), String> {
        if !(4..=100).contains(&passes) {
            return Err("轮次须在4..=100".into());
        }
        Harness::pin(cpu, 0)?;
        let mut results = Vec::with_capacity(32 * (passes + 1));
        let mut metadata = Vec::with_capacity(16);
        let selected = std::env::var("A64SHIM_DIAGNOSTIC_CASE").ok();
        for kernel in Self::kernels() {
            for nodes in [8192_usize, 131072, 262144] {
                if selected
                    .as_ref()
                    .is_some_and(|value| value != &format!("{}:{nodes}", kernel.name))
                {
                    continue;
                }

                if kernel.name == "empty" && nodes != 8192 {
                    continue;
                }
                let length = (nodes * 24).next_multiple_of(4096);
                let repeats = match kernel.name {
                    "empty" => 1,
                    "pointer_walk" | "pointer_quad" => 1_048_576 / nodes,
                    "linear_scan" | "register_stride" => 4_194_304 / nodes,
                    _ => 40,
                };
                let harness = Harness::create(None)?;
                Harness::pin(cpu, harness.tids[1])?;
                ftruncate(&harness.file, Self::FILE_OFFSET + length as u64)
                    .map_err(|e| e.to_string())?;

                let mut bytes = Vec::with_capacity(nodes * 24);
                for i in 0..nodes {
                    let left = if kernel.name.starts_with("pointer_") {
                        (i * 1_664_525 + 1_013_904_223) & (nodes - 1)
                    } else {
                        i * 2 + 1
                    };
                    for value in [i as u64, left as u64, (i * 2 + 2) as u64] {
                        bytes.extend_from_slice(&value.to_le_bytes());
                    }
                }
                harness
                    .file
                    .write_all_at(&bytes, Self::FILE_OFFSET)
                    .map_err(|e| e.to_string())?;
                harness.map(DATA, length as u64, 3, Self::FILE_OFFSET)?;
                let start = kernel.function as *const u8;
                let code_length = kernel.end as usize - start as usize;
                if code_length == 0 || code_length > 4092 || !code_length.is_multiple_of(4) {
                    return Err("原生函数边界不合法".into());
                }
                let source = unsafe { core::slice::from_raw_parts(start, code_length) };
                let mut words: Vec<_> = source
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|w| u32::from_le_bytes(*w))
                    .collect();
                words.push(0xd4000001); // 每批一次终止标记；不执行任何gVisor syscall。
                harness.code(&words)?;
                let clone = NativeCode::new(&harness, source, start as u64, CODE as usize)?;
                let native_function = unsafe {
                    core::mem::transmute::<
                        usize,
                        unsafe extern "C" fn(*const u64, usize, usize) -> u64,
                    >(clone.address)
                };
                let native_pc = native_function as usize;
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
                input.regs[0] = DATA;
                input.regs[1] = nodes as u64;
                input.regs[2] = repeats as u64;
                input.regs[30] = CODE + code_length as u64;
                let expected = if kernel.name == "empty" {
                    0
                } else {
                    nodes as u64 * (nodes as u64 - 1) / 2
                        * repeats as u64
                        * if kernel.name == "pointer_quad" { 4 } else { 1 }
                };
                for native in [true, false] {
                    let (ns, cpu_ns, checksum) =
                        Self::measure(&kernel, &harness, &input, native, native_function)?;
                    if checksum != expected {
                        return Err(format!("{} 首次结果错误", kernel.name));
                    }
                    results.push(AlgorithmSample {
                        kernel: kernel.name,
                        side: if native { "native" } else { "engine" },
                        phase: "first",
                        nodes,
                        repeats,
                        pass: 0,
                        ns,
                        cpu_ns,
                        checksum,
                    });
                }
                let mut versions = harness.engine.probe_blocks();
                let mut stable_batches = 0;
                let mut warmups = 0;
                for pass in 1..=320 {
                    for native in [false, true] {
                        if Self::measure(&kernel, &harness, &input, native, native_function)?.2
                            != expected
                        {
                            return Err("预热结果错误".into());
                        }
                    }
                    let current = harness.engine.probe_blocks();
                    if versions.len() == current.len()
                        && versions
                            .iter()
                            .all(|old| current.iter().any(|new| Arc::ptr_eq(old, new)))
                    {
                        stable_batches += 1;
                    } else {
                        stable_batches = 0;
                    }
                    versions = current;
                    if pass >= 24 && stable_batches >= 64 {
                        warmups = pass;
                        break;
                    }
                }
                if warmups == 0 {
                    return Err(format!("{} 全部入口在320批内未稳定", kernel.name));
                }
                let indexed_words: usize =
                    versions.iter().map(|block| block.emission.code.len()).sum();
                let profiling = versions
                    .iter()
                    .filter(|block| block.emission.tier == a64shim::translate::CodeTier::Profiling)
                    .count();
                let regions = versions
                    .iter()
                    .filter(|block| block.emission.tier == a64shim::translate::CodeTier::Region)
                    .count();
                if std::env::var_os("A64SHIM_PROBE_PROFILE_WAIT").is_some() {
                    eprintln!("NATIVE_CODE {native_pc:x} {code_length:x}");
                    eprintln!(
                        "PROFILE_READY {} {} {}",
                        unsafe { libc::getpid() },
                        unsafe { libc::gettid() },
                        harness.tids[1]
                    );
                    let mut token = [0_u8];
                    std::io::Read::read_exact(&mut std::io::stdin(), &mut token)
                        .map_err(|e| e.to_string())?;
                    if token != *b"G" {
                        return Err("bad profile gate".into());
                    }
                }
                let source_hash = source.iter().fold(0xcbf29ce484222325_u64, |h, b| {
                    (h ^ *b as u64).wrapping_mul(0x100000001b3)
                });
                metadata.push(format!("{{\"suite\":\"algorithm_metadata\",\"kernel\":\"{}\",\"cpu\":{cpu},\"nodes\":{nodes},\"repeats\":{repeats},\"source_words\":{},\"source_fnv64\":\"{source_hash:016x}\",\"indexed_words\":{indexed_words},\"native_pc\":{native_pc},\"shared_data_stack\":true,\"warmups\":{warmups},\"stable_batches\":64,\"contract_scope\":\"all\",\"profiling_entries\":{profiling},\"region_entries\":{regions},\"native_tid\":{},\"engine_tid\":{},\"debug_assertions\":{}}}",kernel.name,code_length/4,unsafe{libc::gettid()},harness.tids[1],cfg!(debug_assertions)));
                for pass in 0..passes {
                    for native in if pass % 2 == 0 {
                        [true, false]
                    } else {
                        [false, true]
                    } {
                        let (ns, cpu_ns, checksum) =
                            Self::measure(&kernel, &harness, &input, native, native_function)?;
                        if checksum != expected {
                            return Err(format!("{} 稳态结果错误", kernel.name));
                        }
                        results.push(AlgorithmSample {
                            kernel: kernel.name,
                            side: if native { "native" } else { "engine" },
                            phase: "steady",
                            nodes,
                            repeats,
                            pass,
                            ns,
                            cpu_ns,
                            checksum,
                        });
                    }
                }
                if let Some(directory) = std::env::var_os("A64SHIM_PROBE_EMISSIONS") {
                    let directory = std::path::PathBuf::from(directory);
                    std::fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
                    let mut mapping = String::new();
                    for block in &versions {
                        let mut native = vec![0_u8; block.emission.code.len() * 4];
                        let read =
                            a64shim::runtime::sys::native_bytes(block.address(), &mut native)
                                .map_err(|e| e.to_string())?;
                        if read != native.len() {
                            return Err("short native code read".into());
                        }
                        let name = format!(
                            "{:x}-c{}",
                            block.emission.guest_pc.0, block.emission.entry.id.0
                        );
                        let mut assembly = String::from(".text\n.global published\npublished:\n");
                        for word in native.as_chunks::<4>().0 {
                            assembly
                                .push_str(&format!(".inst {:#010x}\n", u32::from_le_bytes(*word)));
                        }
                        std::fs::write(directory.join(format!("{name}.native.S")), assembly)
                            .map_err(|e| e.to_string())?;
                        mapping.push_str(&format!(
                            "{:x} {:x} {}\n",
                            block.address().0,
                            native.len(),
                            name
                        ));
                    }
                    std::fs::write(directory.join("native.map"), mapping)
                        .map_err(|e| e.to_string())?;
                }
                let current = harness.engine.probe_blocks();
                if versions.len() != current.len()
                    || versions
                        .iter()
                        .any(|old| !current.iter().any(|new| Arc::ptr_eq(old, new)))
                {
                    return Err(format!("{} 测量期发生版本变化，不能记为稳态", kernel.name));
                }
            }
        }
        if metadata.is_empty() {
            return Err("diagnostic case not found".into());
        }
        // 记录先缓存在内存，所有计时结束后才输出，避免逐轮stdout扰动。
        for line in metadata {
            println!("{line}");
        }
        for r in results {
            println!(
                "{{\"suite\":\"algorithms\",\"kernel\":\"{}\",\"side\":\"{}\",\"phase\":\"{}\",\"cpu\":{cpu},\"nodes\":{},\"repeats\":{},\"pass\":{},\"ns\":{},\"cpu_ns\":{},\"checksum\":{}}}",
                r.kernel, r.side, r.phase, r.nodes, r.repeats, r.pass, r.ns, r.cpu_ns, r.checksum
            );
        }
        Ok(())
    }
}
