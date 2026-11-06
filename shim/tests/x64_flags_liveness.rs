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
