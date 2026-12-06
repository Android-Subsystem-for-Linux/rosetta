//! 独立原生 oracle：原编码只重定位数据页和 ABI 寄存器，不经过 Compiler。

use super::*;

#[repr(C, align(16))]
pub(super) struct Observation {
    pub base: u64,
    pub data: [u64; 2],
    pub flags: u64,
    pub q: [[u8; 16]; 2],
    pub index: u64,
}

const _: () = {
    assert!(core::mem::offset_of!(Observation, base) == 0);
    assert!(core::mem::offset_of!(Observation, data) == 8);
    assert!(core::mem::offset_of!(Observation, flags) == 24);
    assert!(core::mem::offset_of!(Observation, q) == 32);
    assert!(core::mem::offset_of!(Observation, index) == 64);
};

core::arch::global_asm!(
    ".text",
    ".global shim_pair_simd_native_enter",
    ".hidden shim_pair_simd_native_enter",
    "shim_pair_simd_native_enter:",
    "stp x19,x30,[sp,#-16]!",
    "mov x19,x0",
    "mov x16,x1",
    "ldr x0,[x19]",
    "ldp x1,x2,[x19,#8]",
    "ldr x3,[x19,#24]",
    "msr nzcv,x3",
    "ldp q0,q1,[x19,#32]",
    "ldr x3,[x19,#64]",
    "blr x16",
    "str x0,[x19]",
    "stp x1,x2,[x19,#8]",
    "mrs x3,nzcv",
    "str x3,[x19,#24]",
    "stp q0,q1,[x19,#32]",
    "ldp x19,x30,[sp],#16",
    "ret",
);

pub(super) fn prepare(
    window: &mut Window,
    case: &Case,
    before: &Frame,
) -> (Observation, *const u8) {
    let pointer = unsafe { window.base.add(window.page * 2) };
    assert_eq!(
        unsafe {
            libc::mprotect(
                pointer.cast(),
                window.page,
                libc::PROT_READ | libc::PROT_WRITE,
            )
        },
        0
    );
    let mut word = case.word;
    let mut state = Observation {
        base: 0,
        data: [0; 2],
        flags: before.flags,
        q: [[0; 16]; 2],
        index: 0,
    };
    if let Some(base) = case.address.base() {
        let guest = if base == 31 {
            before.sp
        } else {
            before.gpr[base as usize]
        };
        state.base = (window.base as u64).wrapping_add(guest);
        word &= !(31 << 5); // 原生基址固定为 x0，不碰 Android x18 或宿主 SP。
    }
    if let Addressing::Register { index, .. } = case.address {
        state.index = gpr(before, index);
        word = (word & !(31 << 16)) | ((if index == 31 { 31 } else { 3 }) << 16);
    }
    if let Addressing::Literal(address) = case.address {
        let relative = window.base as i64 + address as i64 - pointer as i64;
        assert_eq!(relative & 3, 0);
        word = (word & !(0x7ffff << 5)) | ((((relative / 4) as u32) & 0x7ffff) << 5);
    }
    for (slot, register) in case.payload.registers().iter().copied().enumerate() {
        let hardware = match case.payload {
            Payload::Gpr { .. } => {
                state.data[slot] = gpr(before, register);
                if register == 31 { 31 } else { slot as u32 + 1 }
            }
            Payload::Simd { .. } => {
                state.q[slot] = before.q[register as usize];
                slot as u32
            }
        };
        let shift = if slot == 0 { 0 } else { 10 };
        word = (word & !(31 << shift)) | (hardware << shift);
    }
    unsafe {
        pointer.cast::<u32>().write(word);
        pointer.add(4).cast::<u32>().write(0xd65f_03c0); // ret
        crate::runtime::asm::publish(pointer, pointer, 8);
    }
    assert_eq!(
        unsafe {
            libc::mprotect(
                pointer.cast(),
                window.page,
                libc::PROT_READ | libc::PROT_EXEC,
            )
        },
        0
    );
    (state, pointer)
}

pub(super) unsafe fn enter(state: &mut Observation, instruction: *const u8) {
    unsafe extern "C" {
        fn shim_pair_simd_native_enter(state: *mut Observation, instruction: *const u8);
    }
    unsafe { shim_pair_simd_native_enter(state, instruction) };
}

fn check(case: Case, window: &mut Window) {
    let before = before(&case);
    let mut expected_memory = window.bytes().to_vec();
    let after = case.after(&before, &mut expected_memory);
    let (mut state, pointer) = prepare(window, &case, &before);
    unsafe { enter(&mut state, pointer) };
    if let Some(base) = case.address.base() {
        let original = if base == 31 {
            before.sp
        } else {
            before.gpr[base as usize]
        };
        let expected = original.wrapping_add_signed(
            case.address
                .writeback()
                .map_or(0, |(_, displacement)| displacement),
        );
        assert_eq!(
            state.base.wrapping_sub(window.base as u64),
            expected,
            "{case:?}"
        );
    }
    assert_eq!(state.flags, after.flags, "{case:?}");
    for (slot, register) in case.payload.registers().iter().copied().enumerate() {
        match case.payload {
            Payload::Gpr { .. } => assert_eq!(state.data[slot], gpr(&after, register), "{case:?}"),
            Payload::Simd { .. } => {
                assert_eq!(state.q[slot], after.q[register as usize], "{case:?}")
            }
        }
    }
    assert_eq!(window.bytes(), expected_memory, "{case:?}");
}

#[test]
fn pair_simd_values_addressing_and_writeback_match_independent_native_instruction() {
    let mut window = Window::new();
    let mut cases = recovery::cases();
    for size in 0..=4 {
        for access in [Access::Load, Access::Store] {
            for mode in 0..=3 {
                cases.push(Case::simd_single(size, access, 31, 28, mode));
            }
            for extend in [2, 3, 6, 7] {
                cases.push(Case::simd_index(size, access, 31, 28, 27, extend, true));
            }
        }
    }
    for case in cases {
        // 别名写回是 CONSTRAINED UNPREDICTABLE。本工程明确选择的
        // WBSUPPRESS/Store NONE 由完整模型与 BRK 覆盖，不强迫本机选择一致。
        if matches!(case.payload, Payload::Gpr { .. })
            && case
                .address
                .writeback()
                .is_some_and(|(base, _)| base != 31 && case.payload.registers().contains(&base))
        {
            continue;
        }
        // x0/x3 的原生寄存器重映射不保留 base==index 的别名拓扑。
        // 此类实际发射由完整模型和每字 BRK 验证，不冒充原生别名对照。
        if matches!(case.address, Addressing::Register { base, index, .. } if base == index && base != 31)
        {
            continue;
        }
        window.reset();
        check(case, &mut window);
    }
    for pattern in [0u32, 0x7fff_ffff, 0x8000_0000, 0xffff_ffff] {
        let case = Case::pair(false, 1, Access::Load, [16, 17], 28, 3);
        window.reset();
        let address = case.effective(&before(&case));
        window.bytes_mut()[address..address + 4].copy_from_slice(&pattern.to_le_bytes());
        window.bytes_mut()[address + 4..address + 8].copy_from_slice(&(!pattern).to_le_bytes());
        check(case, &mut window);
    }
}
