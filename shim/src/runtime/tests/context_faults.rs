//! 真实数据访问错误保留内核 ESR；本测试不声称完成 guest ESR 转换或取指故障。

use super::*;
pub(super) mod native;

fn mapping_at(address: u64) -> io::Result<Option<String>> {
    let maps = std::fs::read_to_string("/proc/self/maps")?;
    Ok(maps.lines().find(|line| {
        let Some(range) = line.split_whitespace().next() else { return false; };
        let Some((start, end)) = range.split_once('-') else { return false; };
        matches!((u64::from_str_radix(start, 16), u64::from_str_radix(end, 16)), (Ok(start), Ok(end)) if start <= address && address < end)
    }).map(str::to_owned))
}

// 位定义来自 Linux arch/arm64/include/asm/esr.h；gVisor 的
// pkg/hostarch/hostarch_arm64.go::ESRAccessType 同样使用 EC、WnR 和 CM。
// https://github.com/torvalds/linux/blob/master/arch/arm64/include/asm/esr.h
// signal.c::setup_sigframe 将 thread.fault_code 写入真实 ESR_MAGIC 记录，
// 本测试通过 Fault.syndrome 读取该记录，不从 si_code 合成。
// https://github.com/torvalds/linux/blob/master/arch/arm64/kernel/signal.c
const EC_SHIFT: u32 = 26;
const EC_DABT_LOW: u64 = 0x24;
const IL: u64 = 1 << 25;
const WNR: u64 = 1 << 6;
const CM: u64 = 1 << 8;
const S1PTW: u64 = 1 << 7;
const FNV: u64 = 1 << 10;
const FSC: u64 = 0x3f;
const FSC_TYPE: u64 = 0x3c;
const FSC_TRANSLATION: u64 = 0x04;
const FSC_PERMISSION: u64 = 0x0c;

#[test]
fn real_load_store_faults_retain_native_esr_and_allow_same_thread_retry() {
    let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap();
    let mapping = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            page,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    assert_ne!(mapping, libc::MAP_FAILED);
    assert_eq!(mapping as usize % page, 0);
    let original: Vec<_> = (0..page).map(|i| ((i * 73) ^ (i >> 3)) as u8).collect();
    let mut thread = ExecutionThread::new().unwrap();
    #[cfg(target_os = "android")]
    let errno = unsafe { libc::__errno() };
    #[cfg(target_os = "linux")]
    let errno = unsafe { libc::__errno_location() };
    let architecture = |frame: &Frame| {
        (
            frame.gpr,
            frame.sp,
            frame.pc,
            frame.flags,
            frame.tls,
            frame.q,
            frame.fpcr,
            frame.fpsr,
        )
    };
    // LDR X1,[X1] / STR X0,[X1] become LDR X1,[X27,X1] / STR X0,[X27,X1].
    for (store, source, native) in [
        (false, 0xf940_0021u32, 0xf861_6b61u32),
        (true, 0xf900_0020, 0xf821_6b60),
    ] {
        // LDR X1,[X1] 的目的也是基址，错误时原值属于架构 defined 状态；
        // 不将其他 load 目的的 UNKNOWN 值误写成“必须不变”的断言。
        let code = executable(Isa::A64, &source.to_le_bytes());
        let memory: Vec<_> = code
            .artifact()
            .state_points()
            .iter()
            .filter(|point| point.memory)
            .collect();
        assert_eq!(memory.len(), 1);
        let point = memory[0];
        assert_eq!(point.end - point.start, 4);
        let native_word = u32::from_le_bytes(
            code.artifact().code()[point.start as usize..point.end as usize]
                .try_into()
                .unwrap(),
        );
        assert_eq!(native_word, native, "one register-offset access");
        unsafe { std::ptr::copy_nonoverlapping(original.as_ptr(), mapping.cast::<u8>(), page) };
        assert_eq!(unsafe { libc::mprotect(mapping, page, libc::PROT_NONE) }, 0);
        let mut state = frame(Isa::A64);
        state.gpr[1] = 32;
        state.pc = 0x1000;
        state.flags = 0xb000_0000;
        state.fpcr = 0x0040_0000;
        state.fpsr = 0x0800_0000;
        let before = state.clone();
        let address = unsafe { mapping.cast::<u8>().add(32) };
        let protected_map = mapping_at(address as u64);
        // 在同进程、同线程、同一 VMA/权限/绝对地址下固定比较，
        // 不从 PROT_NONE 或原始 DFSC 推测宿主内核的 si_code 分类。
        unsafe { *errno = libc::ENOENT };
        let Stop::Fault(fault) = unsafe { thread.run(&code, &mut state, mapping as u64) }.unwrap()
        else {
            panic!("PROT_NONE access must fault")
        };
        let fault_errno = unsafe { *errno };
        let native = native::reference(store, address, before.gpr[0]);
        let mut second_state = before.clone();
        unsafe { *errno = libc::ENOENT };
        let second_result = unsafe { thread.run(&code, &mut second_state, mapping as u64) };
        let second_errno = unsafe { *errno };
        let after_map = mapping_at(address as u64);
        let reported_far = state.window_base.wrapping_add(fault.address());
        let far_map = mapping_at(reported_far);
        let native_pc =
            code.mapping.execute.as_ptr() as u64 + code.offset as u64 + u64::from(point.start);
        // 原生 ESR/PC 来自内核记录；FAR 重构值明确使用已归一化地址加回 B。
        // 先留完整观测，任何后续断言失败都不能丢掉原始报告。
        let report = format!(
            "order=DBT1,native,DBT2\nDBT1={fault:?} errno={fault_errno}\nnative={native:?}\nDBT2={second_result:?} errno={second_errno}\ninput_b={:#x} first_frame_b={:#x} second_frame_b={:#x} native_far_reconstructed={reported_far:#x} expected_native_pc={native_pc:#x} source_word={source:08x} native_word={native_word:08x} map_before={protected_map:?} map_after={after_map:?} map_of_reported_far={far_map:?}\n",
            mapping as u64, state.window_base, second_state.window_base
        );
        eprint!("{report}");
        if let Ok(directory) = std::env::var("SHIM_EMIT_DIR") {
            let directory = std::path::Path::new(&directory);
            std::fs::create_dir_all(directory).unwrap();
            std::fs::write(
                directory.join(format!("native-data-abort-{source:08x}.esr")),
                report,
            )
            .unwrap();
        }
        let protected_map = protected_map
            .unwrap()
            .expect("target must have a VMA before DBT access");
        assert_eq!(protected_map.split_whitespace().nth(1), Some("---p"));
        assert_eq!(after_map.unwrap().as_deref(), Some(protected_map.as_str()));
        assert_eq!(far_map.unwrap().as_deref(), Some(protected_map.as_str()));
        let native = native.expect("same-thread native control must return its kernel packet");
        assert_eq!(native.pc, native.expected_pc);
        assert_eq!(
            (native.base, native.address),
            (address as u64, address as u64)
        );
        let native_esr = native
            .syndrome
            .expect("native control must have actual kernel ESR");
        let Stop::Fault(second_fault) = second_result.unwrap() else {
            panic!("second DBT access must fault")
        };
        let classified_bits = 0xfc00_0000 | IL | WNR | CM | S1PTW | FNV | FSC;
        for (observed, frame, error) in [
            (&fault, &state, fault_errno),
            (&second_fault, &second_state, second_errno),
        ] {
            assert_eq!(error, libc::ENOENT);
            assert_eq!(frame.window_base, mapping as u64);
            assert_eq!(architecture(frame), architecture(&before));
            assert_eq!((observed.signal(), observed.address()), (libc::SIGSEGV, 32));
            assert_eq!(observed.native_pc, Some(native_pc));
            assert_eq!(
                (
                    observed.signal(),
                    observed.code(),
                    frame.window_base.wrapping_add(observed.address())
                ),
                (native.signal, native.code, native.address)
            );
            let esr = observed
                .syndrome
                .expect("native data abort must carry the kernel ESR record");
            assert_eq!(esr & classified_bits, native_esr & classified_bits);
            assert_eq!((esr >> EC_SHIFT) & 0x3f, EC_DABT_LOW);
            assert_ne!(esr & IL, 0, "A64 instruction length is 32 bits");
            assert_eq!(esr & WNR != 0, store);
            assert_eq!(esr & (CM | S1PTW | FNV), 0);
            // 不固定页表层级，不读取 ISV=0 时无效的 SAS/SRT 字段。
            assert!(
                matches!((esr & FSC) & FSC_TYPE, FSC_TRANSLATION | FSC_PERMISSION),
                "unexpected native DFSC {:#x}",
                esr & FSC
            );
        }
        assert_eq!(
            unsafe { libc::mprotect(mapping, page, libc::PROT_READ | libc::PROT_WRITE) },
            0
        );
        assert_eq!(
            unsafe { std::slice::from_raw_parts(mapping.cast::<u8>(), page) },
            original
        );
        let mut expected = before;
        let mut expected_memory = original.clone();
        expected.pc = 0x1004;
        if store {
            expected_memory[32..40].copy_from_slice(&expected.gpr[0].to_le_bytes());
        } else {
            expected.gpr[1] = u64::from_le_bytes(original[32..40].try_into().unwrap());
        }
        assert_eq!(
            unsafe { thread.run(&code, &mut state, mapping as u64) }.unwrap(),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(architecture(&state), architecture(&expected));
        assert_eq!(
            unsafe { std::slice::from_raw_parts(mapping.cast::<u8>(), page) },
            expected_memory
        );
    }
    assert_eq!(unsafe { libc::munmap(mapping, page) }, 0);
}
