//! 轻量 x64 测试指令编码辅助，统一传统前缀、ModRM、移位组与 3 字节 VEX 编码。

pub(in crate::runtime::tests) fn width_prefix(width: usize) -> &'static [u8] {
    match width {
        2 => &[0x66],
        8 => &[0x48],
        _ => &[],
    }
}

pub(in crate::runtime::tests) const fn modrm(reg: u8, rm: u8, memory: bool) -> u8 {
    (if memory { 0 } else { 0xc0 }) | ((reg & 7) << 3) | (rm & 7)
}

pub(in crate::runtime::tests) fn legacy(
    locked: bool,
    width: usize,
    opcodes: &[u8],
    modrm_byte: u8,
) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(opcodes.len() + 4);
    if locked {
        bytes.push(0xf0);
    }
    bytes.extend_from_slice(width_prefix(width));
    bytes.extend_from_slice(opcodes);
    bytes.push(modrm_byte);
    bytes
}

pub(in crate::runtime::tests) fn legacy_imm(
    locked: bool,
    width: usize,
    opcodes: &[u8],
    modrm_byte: u8,
    immediate: &[u8],
) -> Vec<u8> {
    let mut bytes = legacy(locked, width, opcodes, modrm_byte);
    bytes.extend_from_slice(immediate);
    bytes
}

pub(in crate::runtime::tests) fn vex3_0f38(
    wide64: bool,
    low_byte2: u8,
    opcode: u8,
    modrm_byte: u8,
) -> Vec<u8> {
    vec![
        0xc4,
        0xe2,
        (u8::from(wide64) << 7) | (low_byte2 & 0x7f),
        opcode,
        modrm_byte,
    ]
}

pub(in crate::runtime::tests) fn shift_group(
    width: usize,
    cl: bool,
    implicit: bool,
    ext: u8,
    rm: u8,
    memory: bool,
) -> Vec<u8> {
    let opcode = match (width == 1, cl, implicit) {
        (true, false, false) => 0xc0,
        (true, false, true) => 0xd0,
        (true, true, _) => 0xd2,
        (false, false, false) => 0xc1,
        (false, false, true) => 0xd1,
        (false, true, _) => 0xd3,
    };
    legacy(false, width, &[opcode], modrm(ext, rm, memory))
}

pub(in crate::runtime::tests) fn unary_group(
    inc_dec: bool,
    locked: bool,
    width: usize,
    ext: u8,
    rm: u8,
    memory: bool,
) -> Vec<u8> {
    let opcode = match (inc_dec, width == 1) {
        (true, true) => 0xfe,
        (true, false) => 0xff,
        (false, true) => 0xf6,
        (false, false) => 0xf7,
    };
    legacy(locked, width, &[opcode], modrm(ext, rm, memory))
}
