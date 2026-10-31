//! x64rt 的 ISA 切换在同一原生调用内完成：A64 `HLT #0x724` 进入 x64，x64
//! SYSCALL 以事件回到 A64 gate，中间不返回 Rust。
use super::*;
use crate::x64rt::{X64rtExit, layout::x64emu_s};
use core::mem::offset_of;

const HLT_ENTER: u32 = 0xd440_0000 | ((crate::x64rt::X64RT_ENTER_HLT as u32) << 5);
const BRK: u32 = 0xd420_0000;
const ENTER: u64 = CALLER;
const X64: u64 = CALLEE;
const EMU: u64 = 0x8000;
// ADD RAX,1；SYSCALL。
const X64_CODE: [u8; 6] = [0x48, 0x83, 0xc0, 0x01, 0x0f, 0x05];

impl Fixture {
    /// EMU 页改为可写共享映射，写入只含本测试关心字段的 x64emu_t。
    fn x64emu(&mut self, rax: u64) {
        assert_eq!(
            unsafe {
                self.space.map([
                    EMU,
                    PAGE,
                    (libc::PROT_READ | libc::PROT_WRITE) as u64,
                    (libc::MAP_FIXED | libc::MAP_SHARED) as u64,
                    7,
                    EMU,
                ])
            }
            .unwrap(),
            EMU
        );
        let mut bytes = vec![0; PAGE as usize];
        let mut put = |offset: usize, value: u64| {
            bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
        };
        put(offset_of!(x64emu_s, regs), rax);
        put(offset_of!(x64emu_s, ip), X64);
        put(offset_of!(x64emu_s, eflags), 0x202);
        put(offset_of!(x64emu_s, fpu_tags), 0xffff);
        bytes[offset_of!(x64emu_s, mxcsr)..][..4].copy_from_slice(&0x1f80u32.to_le_bytes());
        assert_eq!(
            rustix::io::pwrite(&self.file, &bytes, EMU).unwrap(),
            bytes.len()
        );
    }

    fn emu_u64(&self, offset: usize) -> u64 {
        let mut bytes = [0; 8];
        assert_eq!(
            rustix::io::pread(&self.file, &mut bytes, EMU + offset as u64).unwrap(),
            8
        );
        u64::from_le_bytes(bytes)
    }

    fn gate_input(&self) -> Frame {
        let mut input = self.input(ENTER);
        input.gpr[0] = EMU;
        input.window_size = CAPACITY as u64;
        input
    }
}

#[test]
fn hlt_enter_and_x64_syscall_switch_isa_without_leaving_native_code() {
    if Fixture::child("gate::hlt_enter_and_x64_syscall_switch_isa_without_leaving_native_code") {
        return;
    }
    let mut fixture = Fixture::new();
    fixture.x64emu(41);
    let enter = fixture.publish(ENTER, &[HLT_ENTER]);
    fixture.publish(ENTER + 4, &[BRK]);
    fixture.publish_x64(X64, &X64_CODE);
    let input = fixture.gate_input();
    let mut actual = input.clone();
    // 只有两次切换都在原生调用内完成，才会停在 gate 恢复点的 BRK。
    let Stop::Fault(fault) = fixture.execute(&enter, &mut actual) else {
        panic!("the resumed A64 gate must reach its BRK: {actual:?}")
    };
    assert_eq!(fault.signal(), libc::SIGTRAP);
    assert_eq!(actual.isa(), Isa::A64);
    assert_eq!(actual.pc, ENTER + 4);
    assert_eq!(actual.sp, input.sp);
    assert_eq!(actual.gpr[..2], [X64rtExit::Syscall as u64, 0]);
    assert_eq!(fixture.emu_u64(offset_of!(x64emu_s, regs)), 42);
    assert_eq!(
        fixture.emu_u64(offset_of!(x64emu_s, ip)),
        X64 + X64_CODE.len() as u64
    );
    drop(fixture);
    Fixture::complete();
}

#[test]
fn unadmitted_x64_target_returns_the_switched_frame_to_rust() {
    if Fixture::child("gate::unadmitted_x64_target_returns_the_switched_frame_to_rust") {
        return;
    }
    let mut fixture = Fixture::new();
    fixture.x64emu(7);
    let enter = fixture.publish(ENTER, &[HLT_ENTER]);
    let mut actual = fixture.gate_input();
    assert_eq!(
        fixture.execute(&enter, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(actual.isa(), Isa::X64);
    assert_eq!(actual.pc, X64);
    assert_eq!(actual.gpr[0], 7);
    assert_eq!(actual.x64rt, EMU);
    assert_eq!(actual.x64rt_resume.pc, ENTER + 4);
    drop(fixture);
    Fixture::complete();
}
