use super::*;

pub(super) fn initial(isa: Isa) -> Frame {
    let mut frame = Frame::new(isa);
    frame.gpr = core::array::from_fn(|i| 0x0123_4567_0000_0000 | (i as u64 * 0x0101_0101));
    frame.sp = 0x1234_abf0;
    frame.flags = if isa == Isa::A64 { 0x9000_0000 } else { 0x202 };
    frame.tls = [0x1111, 0x2222, 0x3333, 0x4444];
    frame.q = core::array::from_fn(|i| core::array::from_fn(|j| (i * 9 + j * 11) as u8));
    frame.fpcr = 0x0040_0000;
    frame.fpsr = 0x0800_0000;
    frame
}

pub(super) fn source(case: usize) -> Source {
    let (isa, bytes) = match case {
        0 => (
            Isa::A64,
            [0xaa01_03e0u32, 0xb13f_fe30, 0xd100_43ff, 0xd400_0001]
                .into_iter()
                .flat_map(u32::to_le_bytes)
                .collect::<Vec<_>>(),
        ),
        1 => (
            Isa::X64,
            vec![
                0x48, 0x01, 0xd8, 0x48, 0x31, 0xc9, 0x48, 0x81, 0xea, 0xfe, 0xff, 0xff, 0xff, 0x0f,
                0x05,
            ],
        ),
        2 => (Isa::A64, 0xd63f_03c0u32.to_le_bytes().to_vec()),
        3 => (Isa::A64, 0xf940_0020u32.to_le_bytes().to_vec()),
        4 => (Isa::A64, 0x9b1b_7230u32.to_le_bytes().to_vec()),
        5 => (Isa::A64, 0x8b30_63ffu32.to_le_bytes().to_vec()),
        6 => (Isa::A64, 0xb379_3232u32.to_le_bytes().to_vec()),
        7 => (Isa::A64, 0xfa51_0209u32.to_le_bytes().to_vec()),
        8 => (Isa::A64, 0x9e66_0212u32.to_le_bytes().to_vec()),
        9 => (Isa::A64, 0x9e67_0250u32.to_le_bytes().to_vec()),
        10 => (Isa::A64, 0x4e08_0f9fu32.to_le_bytes().to_vec()),
        11 => (Isa::A64, 0x4e18_1f7fu32.to_le_bytes().to_vec()),
        12 => (Isa::A64, 0x4e1c_2ff2u32.to_le_bytes().to_vec()),
        13 => (Isa::A64, 0xf2c2_469cu32.to_le_bytes().to_vec()),
        14 => (
            Isa::X64,
            vec![
                0x01, 0xd8, 0x31, 0xc9, 0x81, 0xea, 0xfe, 0xff, 0xff, 0xff, 0x0f, 0x05,
            ],
        ),
        15 => (
            Isa::A64,
            [0xaa01_03e0u32, 0x313f_fe30, 0x5100_43ff, 0xd400_0001]
                .into_iter()
                .flat_map(u32::to_le_bytes)
                .collect(),
        ),
        16 => (Isa::A64, 0xfa51_0a09u32.to_le_bytes().to_vec()),
        17 => (Isa::X64, vec![0x66, 0x48, 0x0f, 0x05]),
        18 => (Isa::A64, 0xf940_0030u32.to_le_bytes().to_vec()),
        19 => (Isa::A64, 0x3940_0032u32.to_le_bytes().to_vec()),
        20 => (Isa::X64, vec![0x8a, 0x03]),
        21 => (Isa::X64, vec![0x66, 0x8b, 0x03]),
        22 => (Isa::X64, vec![0x8b, 0x03]),
        23 => (Isa::A64, 0xb940_0030u32.to_le_bytes().to_vec()),
        24 => (Isa::A64, 0xf940_0252u32.to_le_bytes().to_vec()),
        25 => {
            let mut bytes = vec![0x48, 0xb8];
            bytes.extend_from_slice(&CHANGED.to_le_bytes());
            bytes.extend_from_slice(&[0x8a, 0x03]);
            (Isa::X64, bytes)
        }
        26 => (Isa::A64, 0x7940_003bu32.to_le_bytes().to_vec()),
        27 => (Isa::A64, 0xf940_03f0u32.to_le_bytes().to_vec()),
        // MOVZ x0,#2；四条 ADD 让循环头前有对齐 NOP；SUBS x0,x0,#1；B.NE 回 SUBS。
        28 => (
            Isa::A64,
            [
                0xd280_0040u32,
                0x9100_0421,
                0x9100_0442,
                0x9100_0463,
                0x9100_0484,
                0xf100_0400,
                0x54ff_ffe1,
                0xd400_0001,
            ]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect(),
        ),
        // ADRP x1,+5 页：MOVZ/MOVK 直接写 x1。
        29 => (Isa::A64, 0xb000_0021u32.to_le_bytes().to_vec()),
        // ADD x28,x28,#0x18（保留寄存器目的）；CMP w26,#0xb9；SUBS x2,x3,#1,LSL #12。
        30 => (
            Isa::A64,
            [0x9100_639cu32, 0x7102_e75f, 0xf140_0462]
                .into_iter()
                .flat_map(u32::to_le_bytes)
                .collect(),
        ),
        // LEA rax,[rip+0x12345678]：guest PC 常数直接写 rax。
        31 => (Isa::X64, vec![0x48, 0x8d, 0x05, 0x78, 0x56, 0x34, 0x12]),
        // LEA rax,[rbx+rcx*4+0x12345]：三步计算，只有最后一步写 rax。
        32 => (
            Isa::X64,
            vec![0x48, 0x8d, 0x84, 0x8b, 0x45, 0x23, 0x01, 0x00],
        ),
        _ => panic!("case"),
    };
    Source::new(isa, BASE, bytes).unwrap()
}
