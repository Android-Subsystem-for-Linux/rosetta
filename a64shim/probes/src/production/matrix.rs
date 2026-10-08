//! 同一输入的原生/DBT 差分。编码来自仓内保存的 NDK Clang oracle;
//! 比较全部 GPR/FPSIMD、NZCV/DIT、逻辑写回和 backing 写入。
use super::{CODE, DATA, DATA_FILE, Harness, STACK};
use a64shim::{
    abi::GuestImage,
    isa::{self, Action, Base, Reg},
    runtime::sys,
};
use std::os::unix::fs::FileExt;

const ATOMICS: u64 = 1 << 8;
const LRCPC: u64 = 1 << 15;
const ILRCPC: u64 = 1 << 26;
const STACK_FILE: u64 = 24 << 20;

#[derive(Clone)]
struct Case {
    name: &'static str,
    words: Vec<u32>,
    required: u64,
    base_reg: usize,
    compare: bool,
    fault: bool,
    base_offset: u64,
}
impl Case {
    fn new(name: &'static str, words: &[u32], required: u64) -> Self {
        Self {
            name,
            words: words.to_vec(),
            required,
            base_reg: 1,
            compare: false,
            fault: false,
            base_offset: 256,
        }
    }
}

pub(super) struct Report {
    pub cases: usize,
    pub unavailable: Vec<&'static str>,
}

pub(super) fn run(harness: &Harness, original: &GuestImage) -> Result<Report, String> {
    let mut cases = vec![
        Case::new("ldr_x_imm", &[0xf9400c20], 0),
        Case::new("str_w_imm", &[0xb9000c20], 0),
        Case::new("ldrsb_x", &[0x39800420], 0),
        Case::new("ldrsh_w", &[0x79c00420], 0),
        Case::new("ldrsw_x", &[0xb9800420], 0),
        Case::new("ldr_q", &[0x3dc00820], 0),
        Case::new("str_d", &[0xfd000420], 0),
        Case::new("ldr_lsl", &[0xf8627820], 0),
        Case::new("str_sxtw", &[0xb822d820], 0),
        Case::new("ldr_q_lsl", &[0x3ce27820], 0),
        Case::new("ldur_x", &[0xf85f8020], 0),
        Case::new("stur_q", &[0x3c9f0020], 0),
        Case::new("ldr_pre", &[0xf8408c20], 0),
        Case::new("str_q_post", &[0x3c810420], 0),
        Case::new("ldp_x", &[0xa9410820], 0),
        Case::new("stp_q_sp_pre", &[0xadbf07e0], 0),
        Case::new("ldp_d_post", &[0x6cc10420], 0),
        Case::new("ldpsw", &[0x69410820], 0),
        Case::new("ldnp", &[0xa8410820], 0),
        Case::new("stnp_q", &[0xac010420], 0),
        Case::new("ld1_group_post", &[0x4cdfa020], 0),
        Case::new("st2_group_post_reg", &[0x4c828820], 0),
        Case::new("ld3_group", &[0x4c404420], 0),
        Case::new("st4_lane_post", &[0x0dbf2820], 0),
        Case::new("ld1r_post", &[0x4ddfc820], 0),
        Case::new("ldar", &[0xc8dffc20], 0),
        Case::new("stlr", &[0x889ffc20], 0),
        Case::new("ldapr", &[0xf8bfc020], LRCPC),
        Case::new("ldapur", &[0xd95f8020], ILRCPC),
        Case::new("stlur", &[0xd9008020], ILRCPC),
        Case::new("cas", &[0xc8a07c22], ATOMICS),
        Case::new("casp_engine_regs", &[0x48307c3c], ATOMICS),
        Case::new("swpal", &[0xf8e08022], ATOMICS),
        Case::new("ldaddal_w", &[0xb8e00022], ATOMICS),
        Case::new("ldeorl", &[0xf8602022], ATOMICS),
        Case::new(
            "exclusive_scalar_loop",
            &[0xc85f7c20, 0x91000400, 0xc8027c20, 0x35ffffa2],
            0,
        ),
        Case::new(
            "exclusive_pair_loop",
            &[0xc87f8820, 0x91000400, 0xc8238820, 0x35ffffa3],
            0,
        ),
    ];
    for case in &mut cases {
        case.compare = matches!(case.name, "cas" | "casp_engine_regs");
    }
    for (name, arithmetic) in [
        ("base_mirror_add", 0x91002021),
        ("base_mirror_adds", 0xb1002021),
        ("base_mirror_subs", 0xf1002021),
    ] {
        cases.push(Case::new(name, &[0xf9400020, arithmetic, 0xf9400023], 0));
    }
    for (name, arithmetic) in [
        ("loop_base_mirror_add", 0x91002021),
        ("loop_base_mirror_adds", 0xb1002021),
        ("loop_base_mirror_subs", 0xf1002021),
    ] {
        cases.push(Case::new(
            name,
            &[0xf9400020, arithmetic, 0xd1000442, 0xb5ffffa2],
            0,
        ));
    }
    cases.push(Case::new(
        "loop_base_post_writeback",
        &[0xf8408420, 0xd1000442, 0xb5ffffc2],
        0,
    ));
    let mut shifted_mirror = Case::new(
        "base_mirror_shifted_fault",
        &[0xf9400020, 0x91400421, 0xf9400023],
        0,
    );
    shifted_mirror.fault = true;
    cases.push(shifted_mirror);
    cases.extend(
        a64shim::isa::exposed::OPS
            .iter()
            .map(|(word, name, required)| Case::new(name, &[*word], *required)),
    );
    for reg in [16usize, 17, 28] {
        let mut case = Case::new(
            match reg {
                16 => "ldr_base_x16",
                17 => "ldr_base_x17",
                _ => "ldr_base_x28",
            },
            &[0xf9400c00 | ((reg as u32) << 5)],
            0,
        );
        case.base_reg = reg;
        cases.push(case);
    }
    let mut pressure = Case::new("exclusive_all_gpr", &[0xc85f7c20], 0);
    pressure
        .words
        .extend((0..31).map(|reg| 0x91000000 | (reg << 5) | reg));
    pressure
        .words
        .extend([0xc8027c20, 0x35000002 | ((-(33i32) as u32 & 0x7ffff) << 5)]);
    cases.push(pressure);
    let mut casp_window = Case::new("exclusive_pressure_casp_window", &[0xc85f7c20], ATOMICS);
    casp_window
        .words
        .extend((0..31).map(|reg| 0x91000000 | (reg << 5) | reg));
    casp_window.words.extend([
        0x48307c3c, // casp x16,x17,x28,x29,[x1]:占用四个临时 GPR。
        0xaa0103e3, 0xf9400866, 0xaa1f03e3,
    ]);
    cases.push(casp_window);
    cases.push(Case::new(
        "exclusive_changed_base",
        &[0xc85f7c20, 0xaa0103e3, 0xc8027c60, 0x35ffffa2, 0xaa1f03e3],
        0,
    ));
    cases.push(Case::new(
        "exclusive_adr_br",
        &[
            0x10000085, 0xc85f7c20, 0xd61f00a0, 0xffffffff, 0xc8027c20, 0x35ffff82, 0xaa1f03e5,
        ],
        0,
    ));
    let mut pressure_fault = Case::new("exclusive_pressure_load_fault", &[0xc85f7c20], 0);
    pressure_fault
        .words
        .extend((0..31).map(|reg| 0x91000000 | (reg << 5) | reg));
    let mut middle_fault = pressure_fault.clone();
    middle_fault.name = "exclusive_pressure_middle_fault";
    middle_fault.words.push(0xf9480023); // ldr x3,[x1,#4096]
    middle_fault.words.push(0xc8027c20);
    middle_fault.fault = true;
    pressure_fault.words.push(0xc8027c20);
    pressure_fault.fault = true;
    pressure_fault.base_offset = 4096;
    cases.extend([pressure_fault, middle_fault]);
    for (name, condition) in [
        ("exclusive_conditional_fallthrough", 0xb4000083),
        ("exclusive_conditional_taken", 0xb5000083),
    ] {
        cases.push(Case::new(
            name,
            &[
                0xc85f7c20, condition, 0x91000400, 0xc8027c20, 0x14000003, 0xd1000400, 0xc8027c20,
                0x35ffff22,
            ],
            0,
        ));
    }
    for (name, word) in [
        ("load_fault", 0xf9400020),
        ("store_fault", 0xf9000020),
        ("writeback_fault", 0xf8408c20),
        ("vector_fault", 0x3dc00020),
    ] {
        let mut case = Case::new(name, &[word], 0);
        case.fault = true;
        case.base_offset = 4096;
        cases.push(case);
    }
    let capabilities = sys::hardware_capabilities();
    let (base, capacity) = harness.engine.probe_window();
    let bytes: Vec<u8> = (0..4096)
        .map(|index| ((index * 17 + 3) % 251) as u8)
        .collect();
    let mut report = Report {
        cases: 0,
        unavailable: Vec::new(),
    };
    for case in cases {
        if capabilities & case.required != case.required {
            report.unavailable.push(case.name);
            continue;
        }
        log::info!("differential={}", case.name);
        let mut input = original.clone();
        input.pc = CODE;
        input.sp = STACK + 512;
        input.regs[case.base_reg] = DATA + case.base_offset;
        input.regs[2] = 16;
        if case.compare {
            let lo = u64::from_ne_bytes(bytes[256..264].try_into().unwrap());
            let hi = u64::from_ne_bytes(bytes[264..272].try_into().unwrap());
            if case.name == "cas" {
                input.regs[0] = lo;
            } else {
                input.regs[16] = lo;
                input.regs[17] = hi;
            }
        }
        for offset in [DATA_FILE, STACK_FILE] {
            harness
                .file
                .write_all_at(&bytes, offset)
                .map_err(|e| e.to_string())?;
        }
        let mut native_input = input.clone();
        // CRC 等纯算术也使用 x1；只有访存基址才投影到宿主窗口。
        // 无条件偏置会让原生参照与 DBT 消费不同的数值输入。
        let mapped_base = case.words.iter().any(|word| matches!(
            isa::decode(*word, CODE).action,
            Action::Memory(memory) if memory.base == Base::Gpr(Reg::new(case.base_reg as u8).unwrap())
        ));
        if mapped_base {
            native_input.regs[case.base_reg] += base.0;
        }
        let mut native =
            crate::reference::run_outcome(native_input, case.words.clone(), base, capacity)
                .map_err(|error| format!("{} 原生参照: {error}", case.name))?;
        if mapped_base {
            native.image.regs[case.base_reg] =
                native.image.regs[case.base_reg].wrapping_sub(base.0);
        }
        let native_signo = i32::from_ne_bytes(native.signal_info[..4].try_into().unwrap());
        if (!case.fault && native_signo != libc::SIGTRAP)
            || (case.fault && native_signo != libc::SIGSEGV)
        {
            return Err(format!(
                "{} 原生参照出现非预期信号 {native_signo}, ESR={:#x}",
                case.name, native.error
            ));
        }
        let mut expected_memory = [vec![0u8; 4096], vec![0u8; 4096]];
        for (index, offset) in [DATA_FILE, STACK_FILE].into_iter().enumerate() {
            harness
                .file
                .read_exact_at(&mut expected_memory[index], offset)
                .map_err(|e| e.to_string())?;
            harness
                .file
                .write_all_at(&bytes, offset)
                .map_err(|e| e.to_string())?;
        }
        let mut translated = case.words.clone();
        translated.push(0xd4000001);
        harness.code(&translated)?;
        let (state, actual, info) = harness.run(&input);
        let expected_pc = if case.fault {
            native.image.pc
        } else {
            CODE + translated.len() as u64 * 4
        };
        let flags = 0xf0000000
            | if capabilities & (1 << 24) != 0 {
                1 << 24
            } else {
                0
            };
        if state
            != if case.fault {
                super::FAULT
            } else {
                super::SYSCALL
            }
            || actual.pc != expected_pc
            || actual.regs != native.image.regs
            || actual.sp != native.image.sp
            || actual.vectors != native.image.vectors
            || actual.tpidr != input.tpidr
            || actual.fpsr != native.image.fpsr
            || actual.fpcr != native.image.fpcr
            || actual.pstate & flags != native.image.pstate & flags
        {
            let mut expected = native.image.clone();
            expected.pc = expected_pc;
            expected.tpidr = input.tpidr;
            return Err(format!(
                "{} 原生/DBT 现场差分失败: state={state}, {}",
                case.name,
                super::image_difference(&actual, &expected)
            ));
        }
        if case.fault
            && (info[..12] != native.signal_info[..12]
                || info[16..24] != native.signal_info[16..24])
        {
            return Err(format!("{} 信号/逻辑故障地址差分失败", case.name));
        }
        for (index, offset) in [DATA_FILE, STACK_FILE].into_iter().enumerate() {
            let mut actual_memory = vec![0u8; 4096];
            harness
                .file
                .read_exact_at(&mut actual_memory, offset)
                .map_err(|e| e.to_string())?;
            if actual_memory != expected_memory[index] {
                return Err(format!("{} backing {index} 写入差分失败", case.name));
            }
        }
        report.cases += 1;
    }
    Ok(report)
}
