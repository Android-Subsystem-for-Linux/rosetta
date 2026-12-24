//! 标志活跃性决定的发射形态；执行结果由 A64 真机用例独立核对。
use shim::{
    backend::{Artifact, Compiler},
    source::{Isa, Source},
    target::{A64Features, Target, X64AddressWidth},
};

fn compile(bytes: &[u8]) -> Artifact {
    let features = A64Features::new(false, false);
    let target = Target::new(features, features)
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48);
    Compiler::compile(Source::new(Isa::X64, 0x1000, bytes).unwrap(), target).unwrap()
}

fn words(artifact: &Artifact) -> Vec<u32> {
    artifact
        .code()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|bytes| u32::from_le_bytes(*bytes))
        .collect()
}

/// 写 x19–x22 或把它俩成对写回 Frame.deferred 的指令。
fn writes_deferred(word: u32) -> bool {
    let destination = word & 31;
    // STP x19,x20 / x21,x22 → Frame.deferred（偏移 0x130/0x140）。
    let deferred_pair = word == 0xa913_5393 || word == 0xa914_5b95;
    deferred_pair
        || (19..=22).contains(&destination) && word & 0x1f00_0000 != 0
        || destination == 22 && (word & 0x7f80_0000) == 0x5280_0000
}

#[test]
fn dead_flag_writes_do_not_touch_the_deferred_record() {
    // ADD rax,rbx；ADD rcx,rdx；ADD rsi,rdi；JMP 远处（块出口读取全部标志）。
    let code = [
        0x48, 0x01, 0xd8, // add rax,rbx
        0x48, 0x01, 0xd1, // add rcx,rdx
        0x48, 0x01, 0xfe, // add rsi,rdi
        0xe9, 0x00, 0x10, 0x00, 0x00, // jmp
    ];
    let artifact = compile(&code);
    let words = words(&artifact);
    // 前两条 ADD 被第三条完整覆盖，各自只剩一条 ADD 指令。
    assert_eq!(words[0], 0x8b03_0000, "add x0,x0,x3: {words:#x?}");
    assert_eq!(words[1], 0x8b02_0021, "add x1,x1,x2: {words:#x?}");
    // 第三条在出口仍需交付：操作数进 x19/x20、结果 x21、类型 x22。
    assert_eq!(
        &words[2..6],
        &[0xaa06_03f3, 0xaa07_03f4, 0xab14_0275, 0xd280_0336]
    );
}

#[test]
fn dead_logical_write_is_a_single_instruction() {
    // XOR RAX,RBX；XOR RAX,RBX；JMP 远处：前一条结果仍被写，但标志被覆盖。
    let code = [
        0x48, 0x31, 0xd8, // xor rax,rbx
        0x48, 0x31, 0xd8, // xor rax,rbx
        0xe9, 0x00, 0x10, 0x00, 0x00, // jmp
    ];
    let artifact = compile(&code);
    let words = words(&artifact);
    assert_eq!(words[0], 0xca03_0000, "eor x0,x0,x3: {words:#x?}");
    assert!(!writes_deferred(words[0]));
}

#[test]
fn inc_after_add_keeps_carry_live_for_the_branch() {
    // ADD rax,rbx；INC rcx；JC 远处。INC 保留 CF，因此 ADD 的 CF 仍被读取。
    let code = [
        0x48, 0x01, 0xd8, // add rax,rbx
        0x48, 0xff, 0xc1, // inc rcx
        0x72, 0x40, // jc
    ];
    let artifact = compile(&code);
    let words = words(&artifact);
    // 记录先于 ADD：x19/x20 保存操作数，ADD 写 x21。
    assert_eq!(
        &words[..3],
        &[0xaa00_03f3, 0xaa03_03f4, 0xab14_0275],
        "{words:#x?}"
    );
}

#[test]
fn dead_shift_uses_the_immediate_form() {
    // SHL rax,3；SHL rax,5；JMP 远处：前一条的标志被后一条覆盖。
    let code = [
        0x48, 0xc1, 0xe0, 0x03, // shl rax,3
        0x48, 0xc1, 0xe0, 0x05, // shl rax,5
        0xe9, 0x00, 0x10, 0x00, 0x00, // jmp
    ];
    let artifact = compile(&code);
    let words = words(&artifact);
    // LSL X0,X0,#3 是 UBFM：sf=1、opc=10、N=1、immr=61、imms=60。
    let lsl3 = 0xd340_0000 | (61 << 16) | (60 << 10);
    assert_eq!(words[0], lsl3, "{words:#x?}");
    assert!(!writes_deferred(words[0]));
    // 第二条 SHL 在出口仍需交付其标志。
    assert!(
        words.iter().any(|word| writes_deferred(*word)),
        "{words:#x?}"
    );
}

#[test]
fn a_shift_by_cl_does_not_hide_an_earlier_writer() {
    // ADD rax,rbx；SHL rdx,cl；JC 远处。CL 可能为零，SHL 不一定覆盖 CF，ADD 必须保留记录。
    let code = [
        0x48, 0x01, 0xd8, // add rax,rbx
        0x48, 0xd3, 0xe2, // shl rdx,cl
        0x72, 0x40, // jc
    ];
    let words = words(&compile(&code));
    assert_eq!(
        &words[..3],
        &[0xaa00_03f3, 0xaa03_03f4, 0xab14_0275],
        "{words:#x?}"
    );
}

#[test]
fn dead_rotate_is_a_single_ror() {
    // ROL rax,13；ADD rbx,rcx；JMP 远处：旋转的 CF/OF 被 ADD 覆盖。
    let code = [
        0x48, 0xc1, 0xc0, 0x0d, // rol rax,13
        0x48, 0x01, 0xcb, // add rbx,rcx
        0xe9, 0x00, 0x10, 0x00, 0x00, // jmp
    ];
    let words = words(&compile(&code));
    // ROR X0,X0,#51 是 EXTR X0,X0,X0,#51。
    assert_eq!(words[0], 0x93c0_cc00, "{words:#x?}");
    assert!(!writes_deferred(words[0]));
}

#[test]
fn non_adjacent_flag_fusion_recovers_exact_rflags_across_memory_ops() {
    use shim::{
        recovery::{NativeState, Pc},
        state::Frame,
    };
    // 0x1000: cmp dword ptr [rsi], eax   (39 06)
    // 0x1002: mov dword ptr [rdi], ebx   (89 1f)  <- 中间 Store 故障点
    // 0x1004: mov ecx, dword ptr [rdx]   (8b 0a)  <- 中间 Load 故障点
    // 0x1006: jne +2 (0x100a)            (75 02)
    // 0x1008: xor eax, eax               (31 c0)
    // 0x100a: xor eax, eax               (31 c0)  <- 覆盖全部标志，令 jne 后标志已死
    let code = [
        0x39, 0x06, 0x89, 0x1f, 0x8b, 0x0a, 0x75, 0x02, 0x31, 0xc0, 0x31, 0xc0,
    ];
    let artifact = compile(&code);
    let emitted = words(&artifact);
    // 融合比较不应写延迟记录；仅最后的 xor eax, eax 在出口写延迟记录。
    let first_store = artifact
        .state_points()
        .iter()
        .find(|p| p.memory && p.pc == Pc::Guest(0x1002))
        .unwrap();
    assert!(
        !emitted[..(first_store.start as usize / 4)]
            .iter()
            .any(|&w| writes_deferred(w)),
        "{emitted:#x?}"
    );
    // 模拟中间 Store (0x1002) 发生 SIGSEGV：x24=[rsi]=5，eax=5 → 必须恢复 ZF=1, PF=1, CF=0。
    let mut saved = Frame::new(Isa::X64);
    saved.flags = 0x202;
    let mut native = NativeState {
        gpr: [0; 31],
        sp: 0,
        pc: u64::from(first_store.start),
        flags: 0,
        q: [[0; 16]; 32],
        fpcr: 0,
        fpsr: 0,
        syndrome: None,
    };
    native.gpr[0] = 5; // eax = 5
    native.gpr[24] = 5; // [rsi] 捕获于 x24
    let recovered = artifact
        .recover(first_store.start, &native, &saved, true)
        .unwrap();
    assert_eq!(recovered.pc, 0x1002);
    assert_eq!(recovered.flags & 0x8d5, 0x44); // ZF=1, PF=1, CF=SF=OF=AF=0

    // 非相等情形：x24=[rsi]=3, eax=5 -> 3 - 5 = -2 -> CF=1, SF=1, AF=1, ZF=0, PF=0, OF=0。
    native.gpr[24] = 3;
    let recovered_lt = artifact
        .recover(first_store.start, &native, &saved, true)
        .unwrap();
    assert_eq!(recovered_lt.flags & 0x8d5, 0x91); // SF(0x80) | AF(0x10) | CF(0x01)
}

#[test]
fn setcc_fusion_and_high_byte_and_add_setbe_guards() {
    // 1. 合法融合：cmp eax, ebx; mov ecx, edx; sete al; xor eax, eax
    let set_ok = [
        0x39, 0xd8, // cmp eax, ebx
        0x89, 0xd1, // mov ecx, edx
        0x0f, 0x94, 0xc0, // sete al
        0x31, 0xc0, // xor eax, eax (覆盖标志)
    ];
    let emitted_ok = words(&compile(&set_ok));
    // CSET w17, eq = CSINC w17, wzr, wzr, ne = 0x1a9f_17f1
    assert!(emitted_ok.contains(&0x1a9f_17f1), "{emitted_ok:#x?}");
    assert!(
        !emitted_ok[..emitted_ok.iter().position(|&w| w == 0x1a9f_17f1).unwrap()]
            .iter()
            .any(|&w| writes_deferred(w)),
        "{emitted_ok:#x?}"
    );

    // 2. HighByte 冲突拒绝：cmp eax, ebx; mov ah, cl; sete dl; xor eax, eax
    //    mov ah, cl 改写 RAX，破坏 CMP(eax, ebx) 的恢复输入，不得融合。
    let high_conflict = [
        0x39, 0xd8, // cmp eax, ebx
        0x88, 0xcc, // mov ah, cl
        0x0f, 0x94, 0xc2, // sete dl
        0x31, 0xc0, // xor eax, eax
    ];
    let emitted_hi = words(&compile(&high_conflict));
    assert!(
        emitted_hi[..4].iter().any(|&w| writes_deferred(w)),
        "mov ah 冲突时必须保留延迟记录: {emitted_hi:#x?}"
    );

    // 3. ADD + SETBE 拒绝融合（x64_nzcv_condition(Add, 6) == None）。
    let add_setbe = [
        0x01, 0xd8, // add eax, ebx
        0x0f, 0x96, 0xc2, // setbe dl
        0x31, 0xc0, // xor eax, eax
    ];
    let emitted_be = words(&compile(&add_setbe));
    assert!(
        emitted_be[..5].iter().any(|&w| writes_deferred(w)),
        "ADD+SETBE 必须回退常规延迟记录路径: {emitted_be:#x?}"
    );
}

#[test]
fn dead_alu_and_fused_compare_immediates_emit_single_instructions() {
    // 1. 死标志 32/64 位立即数 ADD/SUB（含负立即数翻转）、AND/ORR/EOR 直接编码。
    let dead_code = [
        0x83, 0xc0, 0x05, // add eax, 5           -> add w0, w0, #5
        0x83, 0xc0, 0xfb, // add eax, -5          -> sub w0, w0, #5
        0x83, 0xe0, 0x0f, // and eax, 0xf         -> and w0, w0, #0xf
        0x48, 0x83, 0xc8, 0x01, // or rax, 1      -> orr x0, x0, #1
        0x48, 0x83, 0xf0, 0x03, // xor rax, 3     -> eor x0, x0, #3
        0x31, 0xc9, // xor ecx, ecx               -> 覆盖全部标志
        0xe9, 0x00, 0x10, 0x00, 0x00, // jmp
    ];
    let dead_words = words(&compile(&dead_code));
    assert_eq!(
        dead_words[0], 0x1100_1400,
        "add w0, w0, #5: {dead_words:#x?}"
    );
    assert_eq!(
        dead_words[1], 0x5100_1400,
        "sub w0, w0, #5: {dead_words:#x?}"
    );
    // and w0, w0, #0xf (0x1200_0c00), orr x0, x0, #1 (0xb240_0000), eor x0, x0, #3 (0xd240_0400)
    assert_eq!(dead_words[2] & 0xffe0_03ff, 0x1200_0000, "{dead_words:#x?}");
    assert_eq!(dead_words[3] & 0xffe0_03ff, 0xb240_0000, "{dead_words:#x?}");
    assert_eq!(dead_words[4] & 0xffe0_03ff, 0xd240_0000, "{dead_words:#x?}");

    // 2. 融合 CMP 负立即数用 CMN (ADDS WZR/XZR)，0 保持 SUBS #0，TEST 逻辑立即数用 ANDS WZR。
    let cmp_neg1 = [0x83, 0xf8, 0xff, 0x74, 0x02, 0x31, 0xc0, 0x31, 0xc0]; // cmp eax,-1; je
    let w_neg1 = words(&compile(&cmp_neg1));
    assert_eq!(w_neg1[0], 0x3100_041f, "cmn w0, #1: {w_neg1:#x?}");

    let cmp_zero = [0x83, 0xf8, 0x00, 0x74, 0x02, 0x31, 0xc0, 0x31, 0xc0]; // cmp eax,0; je
    let w_zero = words(&compile(&cmp_zero));
    assert_eq!(
        w_zero[0], 0x7100_001f,
        "cmp w0, #0 must stay SUBS: {w_zero:#x?}"
    );

    let cmp_int_min = [
        0x3d, 0x00, 0x00, 0x00, 0x80, 0x74, 0x02, 0x31, 0xc0, 0x31, 0xc0,
    ]; // cmp eax, 0x80000000; je
    let w_min = words(&compile(&cmp_int_min));
    // 0x8000_0000 不能用 CMN 编码（必须物化到寄存器后再 SUBS）。
    assert_ne!(w_min[0] & 0x7f80_001f, 0x3100_001f, "{w_min:#x?}");

    let test_imm = [
        0xa9, 0x0f, 0x00, 0x00, 0x00, 0x75, 0x02, 0x31, 0xc0, 0x31, 0xc0,
    ]; // test eax,0xf; jne
    let w_test = words(&compile(&test_imm));
    assert_eq!(
        w_test[0] & 0xffe0_03ff,
        0x7200_001f,
        "tst w0, #0xf: {w_test:#x?}"
    );
}
