//! 同一输入的原生/DBT 差分。编码来自仓内保存的 NDK Clang oracle;
//! 比较全部 GPR/FPSIMD、NZCV/DIT、逻辑写回和 backing 写入。
use super::{CODE, DATA, DATA_FILE, Harness, STACK, STACK_FILE};
use a64shim::{
    abi::GuestImage,
    isa::{self, Action, Base, Reg},
    runtime::sys,
};
use std::os::unix::fs::FileExt;

const ATOMICS: u64 = 1 << 8;
const LRCPC: u64 = 1 << 15;
const ILRCPC: u64 = 1 << 26;

#[derive(Clone)]
struct Case {
    name: &'static str,
    words: Vec<u32>,
    required: u64,
    base_regs: Vec<usize>,
    pointer_outputs: Vec<usize>,
    values: Vec<(usize, u64)>,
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
            base_regs: vec![1],
            pointer_outputs: Vec::new(),
            values: Vec::new(),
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
    for (reg, name, fault_name) in [
        (3, "mapped_scope_x3", "mapped_scope_fault_x3"),
        (16, "mapped_scope_x16", "mapped_scope_fault_x16"),
        (17, "mapped_scope_x17", "mapped_scope_fault_x17"),
        (28, "mapped_scope_x28", "mapped_scope_fault_x28"),
    ] {
        let mov_from = |dst| 0xaa0003e0 | (reg << 16) | dst;
        let load = |dst| 0xf8408400 | (reg << 5) | dst;
        let mut normal = Case::new(
            name,
            &[
                mov_from(4),
                0x91002000 | (reg << 5) | reg,
                load(0),
                mov_from(6),
                0xd1002000 | (reg << 5) | reg,
                load(2),
                0xaa0403e0 | reg,
                0xf9400007 | (reg << 5),
            ],
            0,
        );
        normal.base_regs = vec![reg as usize];
        normal.pointer_outputs = vec![4, 6];
        let mut fault = Case::new(fault_name, &[mov_from(4), load(0), mov_from(6), load(2)], 0);
        fault.base_regs = normal.base_regs.clone();
        fault.pointer_outputs = normal.pointer_outputs.clone();
        fault.base_offset = 4096 - 8;
        fault.fault = true;
        cases.extend([normal, fault]);
    }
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
        case.base_regs = vec![reg];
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
    for (name, word) in [
        ("window_indexed_ldr_x", 0xf94000b0),
        ("window_indexed_str_x", 0xf90000b1),
        ("window_indexed_ldr_w", 0xb94000b0),
        ("window_indexed_str_w", 0xb90000b1),
        ("window_indexed_ldrb", 0x394000b0),
        ("window_indexed_strb", 0x390000b1),
        ("window_indexed_ldrh", 0x794000b0),
        ("window_indexed_strh", 0x790000b1),
        ("window_indexed_ldrsb_x", 0x398000b0),
        ("window_indexed_ldrsb_w", 0x39c000b0),
        ("window_indexed_ldrsh_x", 0x798000b1),
        ("window_indexed_ldrsh_w", 0x79c000b1),
        ("window_indexed_ldrsw", 0xb98000b0),
        ("window_indexed_ldr_q", 0x3dc000a2),
        ("window_indexed_str_q", 0x3d8000a2),
        ("window_indexed_ldr_b", 0x3d4000a1),
        ("window_indexed_str_b", 0x3d0000a1),
        ("window_indexed_ldr_h", 0x7d4000a2),
        ("window_indexed_str_h", 0x7d0000a2),
        ("window_indexed_ldr_s", 0xbd4000a2),
        ("window_indexed_str_s", 0xbd0000a2),
        ("window_indexed_ldr_d", 0xfd4000a2),
        ("window_indexed_str_d", 0xfd0000a2),
    ] {
        for fault in [false, true] {
            let mut words = vec![0xf9400020, 0xf9400083]; // LDR x0,[x1]; LDR x3,[x4].
            if fault {
                words.push(0x914004a5);
            } // ADD x5,x5,#4096.
            words.push(word);
            let mut case = Case::new(name, &words, 0);
            case.base_regs = vec![1, 4, 5];
            case.fault = fault;
            cases.push(case);
        }
    }
    for fault in [false, true] {
        let mut words = vec![0xf9400200, 0xf9400224]; // LDR x0,[x16]; LDR x4,[x17].
        if fault {
            words.push(0x9140079c); // ADD x28,x28,#4096.
        }
        words.extend([0xf9400385, 0xf94003e9]); // LDR x5,[x28]; LDR x9,[SP].
        let mut case = Case::new("window_indexed_engine_bases_sp", &words, 0);
        case.base_regs = vec![16, 17, 28];
        case.fault = fault;
        cases.push(case);
    }
    for (name, base, update, v4, v5, sign) in [
        ("mapped_var_add_lsl", 3, 0x8b040c63, 1_u64, 0_u64, 1),
        ("mapped_var_sub_lsr", 3, 0xcb440463, 16_u64, 0_u64, -1),
        (
            "mapped_var_add_asr",
            3,
            0x8b840c63,
            18446744073709551552_u64,
            0_u64,
            -1,
        ),
        ("mapped_var_add_uxtw", 3, 0x8b244863, 2_u64, 0_u64, 1),
        (
            "mapped_var_sub_sxtw",
            3,
            0xcb24c463,
            4294967292_u64,
            0_u64,
            1,
        ),
        ("mapped_var_madd", 3, 0x9b050c83, 2_u64, 4_u64, 1),
        ("mapped_var_msub", 3, 0x9b058c83, 2_u64, 4_u64, -1),
        ("mapped_var_add_imm", 3, 0x91002063, 0_u64, 0_u64, 1),
        ("mapped_var_add_lsl", 16, 0x8b040e10, 1_u64, 0_u64, 1),
        ("mapped_var_sub_lsr", 16, 0xcb440610, 16_u64, 0_u64, -1),
        (
            "mapped_var_add_asr",
            16,
            0x8b840e10,
            18446744073709551552_u64,
            0_u64,
            -1,
        ),
        ("mapped_var_add_uxtw", 16, 0x8b244a10, 2_u64, 0_u64, 1),
        (
            "mapped_var_sub_sxtw",
            16,
            0xcb24c610,
            4294967292_u64,
            0_u64,
            1,
        ),
        ("mapped_var_madd", 16, 0x9b054090, 2_u64, 4_u64, 1),
        ("mapped_var_msub", 16, 0x9b05c090, 2_u64, 4_u64, -1),
        ("mapped_var_add_imm", 16, 0x91002210, 0_u64, 0_u64, 1),
        ("mapped_var_add_lsl", 17, 0x8b040e31, 1_u64, 0_u64, 1),
        ("mapped_var_sub_lsr", 17, 0xcb440631, 16_u64, 0_u64, -1),
        (
            "mapped_var_add_asr",
            17,
            0x8b840e31,
            18446744073709551552_u64,
            0_u64,
            -1,
        ),
        ("mapped_var_add_uxtw", 17, 0x8b244a31, 2_u64, 0_u64, 1),
        (
            "mapped_var_sub_sxtw",
            17,
            0xcb24c631,
            4294967292_u64,
            0_u64,
            1,
        ),
        ("mapped_var_madd", 17, 0x9b054491, 2_u64, 4_u64, 1),
        ("mapped_var_msub", 17, 0x9b05c491, 2_u64, 4_u64, -1),
        ("mapped_var_add_imm", 17, 0x91002231, 0_u64, 0_u64, 1),
        ("mapped_var_add_lsl", 28, 0x8b040f9c, 1_u64, 0_u64, 1),
        ("mapped_var_sub_lsr", 28, 0xcb44079c, 16_u64, 0_u64, -1),
        (
            "mapped_var_add_asr",
            28,
            0x8b840f9c,
            18446744073709551552_u64,
            0_u64,
            -1,
        ),
        ("mapped_var_add_uxtw", 28, 0x8b244b9c, 2_u64, 0_u64, 1),
        (
            "mapped_var_sub_sxtw",
            28,
            0xcb24c79c,
            4294967292_u64,
            0_u64,
            1,
        ),
        ("mapped_var_madd", 28, 0x9b05709c, 2_u64, 4_u64, 1),
        ("mapped_var_msub", 28, 0x9b05f09c, 2_u64, 4_u64, -1),
        ("mapped_var_add_imm", 28, 0x9100239c, 0_u64, 0_u64, 1),
    ] {
        for fault in [false, true] {
            let words = [
                0xaa0003e7 | (base << 16),
                update,
                0xf9400000 | (base << 5),
                0xaa0003e9 | (base << 16),
                update,
                0xf9400002 | (base << 5),
            ];
            let mut case = Case::new(name, &words, 0);
            case.base_regs = vec![base as usize];
            case.pointer_outputs = vec![7, 9];
            case.values = vec![(4, v4), (5, v5)];
            case.base_offset = if fault {
                if sign > 0 { 4096 - 16 } else { 8 }
            } else {
                256
            };
            case.fault = fault;
            cases.push(case);
        }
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
        input.regs[2] = 16;
        for &(reg, value) in &case.values {
            input.regs[reg] = value;
        }
        for &reg in &case.base_regs {
            input.regs[reg] = DATA + case.base_offset;
        }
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
        let mapped_bases: Vec<_> = case
            .base_regs
            .iter()
            .copied()
            .filter(|reg| {
                case.words.iter().any(|word| matches!(
                isa::decode(*word, CODE).action,
                Action::Memory(memory) if memory.base == Base::Gpr(Reg::new(*reg as u8).unwrap())
            ))
            })
            .collect();
        for &reg in &mapped_bases {
            native_input.regs[reg] += base.0;
        }
        let mut native =
            crate::reference::run_outcome(native_input, case.words.clone(), base, capacity)
                .map_err(|error| format!("{} 原生参照: {error}", case.name))?;
        for &reg in mapped_bases.iter().chain(&case.pointer_outputs) {
            native.image.regs[reg] = native.image.regs[reg].wrapping_sub(base.0);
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
