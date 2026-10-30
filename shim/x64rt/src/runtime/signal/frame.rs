//! Linux x86_64 rt 信号帧与 FXSAVE 映像；每次交付独立存放在 guest 栈上。
use super::{SignalResult, error_number};
use crate::{
    abi::{
        X64_SS_DISABLE, X64_SS_ONSTACK, X64SignalAction, X64SignalStack, X64State, X64rtControl,
    },
    runtime::syscall::{copy_from_user, copy_to_user},
};

const RAX: usize = 0;
const RSP: usize = 4;
const SA_RESTORER: u64 = 0x0400_0000;
const UCONTEXT_SIZE: usize = 304;
const SIGINFO_SIZE: usize = 128;
const FRAME_SIZE: usize = 8 + UCONTEXT_SIZE + SIGINFO_SIZE;
const FPSTATE_SIZE: usize = 832;
const YMM_OFFSET: usize = 576;
const SUPPORTED_FEATURES: u64 = 7;
const FPSTATE_ALIGN: u64 = 64;
const MCONTEXT: usize = 40;
const FPSTATE_POINTER: usize = MCONTEXT + 23 * 8;
const SIGNAL_MASK: usize = MCONTEXT + 256;
const FP_SOFTWARE: usize = 464;
const FP_MAGIC1: u32 = 0x4650_5853;
const FP_MAGIC2: u32 = 0x4650_5845;
const MXCSR_MASK: u32 = 0xffbf;
const RESTORABLE_FLAGS: u64 = 0x0005_0dd5;
const UC_SIGCONTEXT_SS: u64 = 2;

pub(super) fn write(
    control: &X64rtControl,
    action: &X64SignalAction,
    oldmask: u64,
) -> SignalResult<(u64, u64, u64)> {
    if action.flags & SA_RESTORER == 0 || action.restorer == 0 {
        return Err(error_number(libc::EFAULT));
    }
    let current = control.x64.gpr[RSP];
    let alternate = control.signal_stack;
    let use_alternate =
        action.flags & libc::SA_ONSTACK as u64 != 0 && alternate.flags & X64_SS_DISABLE == 0;
    let switch_alternate = use_alternate && !alternate.contains(current);
    let base = if switch_alternate {
        alternate.top()
    } else {
        current
    };
    let redzone = if switch_alternate {
        base
    } else {
        base.wrapping_sub(128)
    };
    let fpstate = redzone.wrapping_sub(FPSTATE_SIZE as u64 + 4) & !(FPSTATE_ALIGN - 1);
    let stack = (fpstate.wrapping_sub(FRAME_SIZE as u64) & !15).wrapping_sub(8);
    if switch_alternate && !alternate.contains(stack) {
        return Err(error_number(libc::EFAULT));
    }
    let saved_stack = X64SignalStack {
        flags: alternate.flags | if use_alternate { X64_SS_ONSTACK } else { 0 },
        ..alternate
    };
    let context_address = stack + 8;
    let info_address = context_address + UCONTEXT_SIZE as u64;
    let context = make_context(control, oldmask, fpstate, saved_stack);
    copy_to_user(stack, &action.restorer.to_ne_bytes())?;
    copy_to_user(context_address, &context)?;
    copy_to_user(info_address, &control.fault.info)?;
    copy_to_user(fpstate, &fp_image(&control.x64))?;
    copy_to_user(fpstate + FPSTATE_SIZE as u64, &FP_MAGIC2.to_ne_bytes())?;
    Ok((stack, info_address, context_address))
}

pub(super) fn read(
    control: &X64rtControl,
) -> SignalResult<([u8; UCONTEXT_SIZE], Option<[u8; FPSTATE_SIZE]>)> {
    let mut context = [0; UCONTEXT_SIZE];
    copy_from_user(control.x64.gpr[RSP], &mut context)?;
    let pointer = get_u64(&context, FPSTATE_POINTER);
    let fpstate = if pointer == 0 {
        None
    } else {
        let mut image = [0; FPSTATE_SIZE];
        copy_from_user(pointer, &mut image)?;
        validate_fp(&image)?;
        Some(image)
    };
    Ok((context, fpstate))
}

pub(super) fn restore(
    control: &mut X64rtControl,
    context: &[u8; UCONTEXT_SIZE],
    fpstate: Option<&[u8; FPSTATE_SIZE]>,
) {
    let mut next = control.x64.clone();
    for index in 0..8 {
        next.gpr[8 + index] = get_greg(context, index);
    }
    for (index, register) in [
        (8, 7),
        (9, 6),
        (10, 5),
        (11, 3),
        (12, 2),
        (13, RAX),
        (14, 1),
        (15, RSP),
    ] {
        next.gpr[register] = get_greg(context, index);
    }
    next.pc = get_greg(context, 16);
    next.flags = (next.flags & !RESTORABLE_FLAGS) | (get_greg(context, 17) & RESTORABLE_FLAGS);
    next.deferred = [0; 4];
    if let Some(image) = fpstate {
        restore_fp(&mut next, image);
    } else {
        reset_fp(&mut next);
    }
    control.x64 = next;
}

pub(super) fn mask(context: &[u8; UCONTEXT_SIZE]) -> u64 {
    get_u64(context, SIGNAL_MASK)
}

pub(super) fn stack(context: &[u8; UCONTEXT_SIZE]) -> X64SignalStack {
    X64SignalStack {
        sp: get_u64(context, 16),
        flags: get_u32(context, 24),
        padding: 0,
        size: get_u64(context, 32),
    }
}

pub(super) fn reset_fp(state: &mut X64State) {
    state.q = [[0; 16]; 32];
    state.x87_status = 0x037f | (0xffff_u64 << 32);
    state.x87_ip = 0;
    state.x87_dp = 0;
    state.mxcsr = 0x1f80;
    state.x87 = [[0; 16]; 8];
}

fn make_context(
    control: &X64rtControl,
    oldmask: u64,
    fpstate: u64,
    stack: X64SignalStack,
) -> [u8; UCONTEXT_SIZE] {
    let mut context = [0; UCONTEXT_SIZE];
    put_u64(&mut context, 0, UC_SIGCONTEXT_SS);
    put_u64(&mut context, 16, stack.sp);
    put_u32(&mut context, 24, stack.flags);
    put_u64(&mut context, 32, stack.size);
    for index in 0..8 {
        put_greg(&mut context, index, control.x64.gpr[8 + index]);
    }
    for (index, register) in [
        (8, 7),
        (9, 6),
        (10, 5),
        (11, 3),
        (12, 2),
        (13, RAX),
        (14, 1),
        (15, RSP),
    ] {
        put_greg(&mut context, index, control.x64.gpr[register]);
    }
    put_greg(&mut context, 16, control.x64.pc);
    put_greg(&mut context, 17, control.x64.flags);
    put_greg(&mut context, 18, 0x33 | (0x2b << 48));
    put_greg(&mut context, 19, control.fault.error_code);
    put_greg(&mut context, 20, control.fault.trap_number);
    put_greg(&mut context, 21, oldmask);
    let cr2 = u64::from_ne_bytes(control.fault.info[16..24].try_into().unwrap());
    put_greg(&mut context, 22, cr2);
    put_u64(&mut context, FPSTATE_POINTER, fpstate);
    put_u64(&mut context, SIGNAL_MASK, oldmask);
    context
}

fn fp_image(state: &X64State) -> [u8; FPSTATE_SIZE] {
    let mut image = [0; FPSTATE_SIZE];
    put_u32(&mut image, 0, state.x87_status as u32);
    put_u16(&mut image, 6, (state.x87_status >> 48) as u16);
    let full_tag = (state.x87_status >> 32) as u16;
    image[4] = (0..8).fold(0u8, |tag, index| {
        tag | (u8::from(((full_tag >> (index * 2)) & 3) != 3) << index)
    });
    put_u64(&mut image, 8, state.x87_ip);
    put_u64(&mut image, 16, state.x87_dp);
    put_u32(&mut image, 24, state.mxcsr as u32);
    put_u32(&mut image, 28, MXCSR_MASK);
    for (index, value) in state.x87.iter().enumerate() {
        image[32 + index * 16..42 + index * 16].copy_from_slice(&value[..10]);
    }
    for (index, value) in state.q.iter().take(16).enumerate() {
        image[160 + index * 16..176 + index * 16].copy_from_slice(value);
    }
    put_u64(&mut image, 512, SUPPORTED_FEATURES);
    for (index, value) in state.q[16..].iter().enumerate() {
        image[YMM_OFFSET + index * 16..YMM_OFFSET + (index + 1) * 16].copy_from_slice(value);
    }
    put_u32(&mut image, FP_SOFTWARE, FP_MAGIC1);
    put_u32(&mut image, FP_SOFTWARE + 4, FPSTATE_SIZE as u32);
    put_u64(&mut image, FP_SOFTWARE + 8, SUPPORTED_FEATURES);
    put_u32(&mut image, FP_SOFTWARE + 16, FPSTATE_SIZE as u32);
    image
}

fn validate_fp(image: &[u8; FPSTATE_SIZE]) -> SignalResult<()> {
    let valid = get_u32(image, FP_SOFTWARE) == FP_MAGIC1
        && get_u32(image, FP_SOFTWARE + 4) == FPSTATE_SIZE as u32
        && get_u64(image, FP_SOFTWARE + 8) & !SUPPORTED_FEATURES == 0
        && get_u64(image, 512) & !SUPPORTED_FEATURES == 0
        && get_u32(image, FP_SOFTWARE + 16) == FPSTATE_SIZE as u32
        && get_u32(image, 24) & !MXCSR_MASK == 0;
    if valid {
        Ok(())
    } else {
        Err(error_number(libc::EFAULT))
    }
}

fn restore_fp(state: &mut X64State, image: &[u8; FPSTATE_SIZE]) {
    let mut full_tag = 0u64;
    for index in 0..8 {
        if image[4] & (1 << index) == 0 {
            full_tag |= 3u64 << (index * 2);
        }
    }
    state.x87_status =
        u64::from(get_u32(image, 0)) | (full_tag << 32) | (u64::from(get_u16(image, 6)) << 48);
    state.x87_ip = get_u64(image, 8);
    state.x87_dp = get_u64(image, 16);
    state.mxcsr = u64::from(get_u32(image, 24));
    for (index, value) in state.x87.iter_mut().enumerate() {
        value.copy_from_slice(&image[32 + index * 16..48 + index * 16]);
    }
    for (index, value) in state.q.iter_mut().take(16).enumerate() {
        value.copy_from_slice(&image[160 + index * 16..176 + index * 16]);
    }
    if get_u64(image, 512) & 4 != 0 {
        for (index, value) in state.q[16..].iter_mut().enumerate() {
            value.copy_from_slice(&image[YMM_OFFSET + index * 16..YMM_OFFSET + (index + 1) * 16]);
        }
    } else {
        state.q[16..].fill([0; 16]);
    }
}

fn get_greg(context: &[u8; UCONTEXT_SIZE], index: usize) -> u64 {
    get_u64(context, MCONTEXT + index * 8)
}

fn put_greg(context: &mut [u8; UCONTEXT_SIZE], index: usize, value: u64) {
    put_u64(context, MCONTEXT + index * 8, value);
}

fn get_u16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_ne_bytes(bytes[offset..offset + 2].try_into().unwrap())
}

fn get_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_ne_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn get_u64(bytes: &[u8], offset: usize) -> u64 {
    u64::from_ne_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

fn put_u16(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_ne_bytes());
}

fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_ne_bytes());
}

fn put_u64(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_ne_bytes());
}
