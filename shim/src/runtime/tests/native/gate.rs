//! xta64 的 ISA 切换在同一原生调用内完成：A64 `HLT #0x724` 进入 x64，x64
//! SYSCALL 以事件回到 A64 gate，中间不返回 Rust。
use super::*;
use crate::xta64::{Xta64Exit, layout::x64emu_s};
use core::mem::offset_of;

mod repeated;

const HLT_ENTER: u32 = 0xd440_0000 | ((crate::xta64::XTA64_ENTER_HLT as u32) << 5);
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
        input.gpr[2] = crate::xta64::Xta64Options::BOX64_DEFAULT.to_register();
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
    assert_eq!(actual.gpr[..2], [Xta64Exit::Syscall as u64, 0]);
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
    assert_eq!(actual.xta64, EMU);
    assert_eq!(actual.xta64_resume.pc, ENTER + 4);
    drop(fixture);
    Fixture::complete();
}

/// bridge 直接调用的完整往返：x64 CALL bridge，按 AAPCS64 调用 A64 目标，返回点
/// `HLT #0x725` 恢复 x64，再经 x64 SYSCALL 回到 gate。
mod bridge {
    use super::*;
    use crate::xta64::{XTA64_BRIDGE_SLOTS, XTA64_RETURN_HLT, Xta64Bridges};

    const HLT_RETURN: u32 = 0xd440_0000 | ((XTA64_RETURN_HLT as u32) << 5);
    const ADD_X0_X0_X1: u32 = 0x8b01_0000;
    const BRIDGE: u64 = 0x6000;
    const TARGET: u64 = REMOTE;
    const RETURN: u64 = LAST;
    const BRIDGES: u64 = 0x10000;
    const WRAPPER: u64 = 0x0012_3450;
    /// x64 栈与 A64 栈：窗口末尾两页可写。
    const STACKS: u64 = CAPACITY as u64 - 2 * PAGE;
    const RSP: u64 = STACKS + PAGE;
    // MOV EDI,40；MOV ESI,2；MOV EBX,0x77；CALL BRIDGE；SYSCALL。
    const CALL_END: u64 = X64 + 20;

    fn x64_code() -> Vec<u8> {
        let call = (BRIDGE as i64 - CALL_END as i64) as i32;
        let mut code = vec![
            0xbf, 40, 0, 0, 0, 0xbe, 2, 0, 0, 0, 0xbb, 0x77, 0, 0, 0, 0xe8,
        ];
        code.extend_from_slice(&call.to_le_bytes());
        code
    }

    impl Fixture {
        fn writable(&mut self, address: u64, length: u64) {
            assert_eq!(
                unsafe {
                    self.space.map([
                        address,
                        length,
                        (libc::PROT_READ | libc::PROT_WRITE) as u64,
                        (libc::MAP_FIXED | libc::MAP_SHARED) as u64,
                        7,
                        address,
                    ])
                }
                .unwrap(),
                address
            );
        }

        fn put(&self, address: u64, bytes: &[u8]) {
            assert_eq!(
                rustix::io::pwrite(&self.file, bytes, address).unwrap(),
                bytes.len()
            );
        }

        /// 布置 bridge、A64 目标与返回点、x64 调用方；registered 决定 wrapper 是否已登记。
        fn bridge(&mut self, registered: bool, target: &[u32]) -> (Arc<Executable>, Frame) {
            self.x64emu(0);
            self.put(
                EMU + offset_of!(x64emu_s, regs) as u64 + 32,
                &RSP.to_le_bytes(),
            );
            self.writable(STACKS, 2 * PAGE);
            let size = size_of::<Xta64Bridges>() as u64;
            self.writable(BRIDGES, size.next_multiple_of(PAGE));
            self.put(BRIDGES, &RETURN.to_le_bytes());
            if registered {
                let slot = (WRAPPER >> 2) as usize & (XTA64_BRIDGE_SLOTS - 1);
                self.put(BRIDGES + 8 + 8 * slot as u64, &WRAPPER.to_le_bytes());
            }
            let mut bridge = vec![0xcc, b'S', b'C'];
            bridge.extend_from_slice(&WRAPPER.to_le_bytes());
            bridge.extend_from_slice(&TARGET.to_le_bytes());
            bridge.push(0xc3);
            self.publish_x64(BRIDGE, &bridge);
            self.publish_x64(BRIDGE + 19, &[0xc3]);
            self.publish(TARGET, target);
            self.publish(RETURN, &[HLT_RETURN]);
            self.publish_x64(X64, &x64_code());
            self.publish_x64(CALL_END, &[0x0f, 0x05]);
            let enter = self.publish(ENTER, &[HLT_ENTER]);
            self.publish(ENTER + 4, &[BRK]);
            let mut input = self.gate_input();
            input.gpr[1] = BRIDGES;
            input.sp = STACKS + PAGE - 0x100;
            (enter, input)
        }
    }

    #[test]
    fn registered_wrapper_calls_the_a64_target_without_leaving_native_code() {
        if Fixture::child(
            "gate::bridge::registered_wrapper_calls_the_a64_target_without_leaving_native_code",
        ) {
            return;
        }
        let mut fixture = Fixture::new();
        let (enter, input) = fixture.bridge(true, &[ADD_X0_X0_X1, RET]);
        let mut actual = input.clone();
        // 任一段未命中或回到 Rust 都会以 Boundary 返回，到不了 gate 恢复点的 BRK。
        let Stop::Fault(fault) = fixture.execute(&enter, &mut actual) else {
            panic!("the bridge round trip must reach the gate BRK: {actual:?}")
        };
        assert_eq!(fault.signal(), libc::SIGTRAP);
        assert_eq!(
            (actual.isa(), actual.pc, actual.sp),
            (Isa::A64, ENTER + 4, input.sp)
        );
        assert_eq!(actual.gpr[..2], [Xta64Exit::Syscall as u64, 0]);
        let reg = |index: usize| fixture.emu_u64(offset_of!(x64emu_s, regs) + index * 8);
        assert_eq!(reg(0), 42, "RAX is the A64 x0 result");
        assert_eq!(reg(3), 0x77, "RBX survives the call");
        assert_eq!(reg(4), RSP, "the bridge RET popped the CALL return address");
        assert_eq!(fixture.emu_u64(offset_of!(x64emu_s, ip)), CALL_END + 2);
        drop(fixture);
        Fixture::complete();
    }

    /// A64 目标在调用中途经 Sentry 往返：Context 只带回 A64 架构现场，x64 会话须在
    /// 交出前存入记录，返回点再从记录恢复。
    #[test]
    fn session_parked_before_a_sentry_round_trip_returns_from_the_record() {
        if Fixture::child(
            "gate::bridge::session_parked_before_a_sentry_round_trip_returns_from_the_record",
        ) {
            return;
        }
        const SVC: u32 = 0xd400_0001;
        let mut fixture = Fixture::new();
        let (enter, input) = fixture.bridge(true, &[ADD_X0_X0_X1, SVC, RET]);
        let resume = fixture.publish(TARGET + 8, &[RET]);
        let mut actual = input.clone();
        assert_eq!(
            fixture.execute(&enter, &mut actual),
            Stop::Boundary(ExitKind::Syscall)
        );
        assert_eq!(
            (actual.isa(), actual.xta64),
            (Isa::A64, EMU),
            "session still live"
        );
        // SAFETY: 测试执行线程已安装信号处置，窗口随 fixture 存活。
        unsafe { crate::runtime::gate::Gate::park(&mut actual) }.unwrap();
        assert_eq!(actual.xta64, 0);
        let mut sentry = Frame::new(Isa::A64);
        sentry.gpr = actual.gpr;
        sentry.sp = actual.sp;
        sentry.flags = actual.flags;
        sentry.tls = actual.tls;
        sentry.q = actual.q;
        sentry.fpcr = actual.fpcr;
        sentry.fpsr = actual.fpsr;
        sentry.window_size = CAPACITY as u64;
        let Stop::Fault(fault) = fixture.execute(&resume, &mut sentry) else {
            panic!("the restored session must reach the gate BRK: {sentry:?}")
        };
        assert_eq!(fault.signal(), libc::SIGTRAP);
        assert_eq!(
            (sentry.isa(), sentry.pc, sentry.sp),
            (Isa::A64, ENTER + 4, input.sp)
        );
        assert_eq!(sentry.gpr[..2], [Xta64Exit::Syscall as u64, 0]);
        let reg = |index: usize| fixture.emu_u64(offset_of!(x64emu_s, regs) + index * 8);
        assert_eq!((reg(0), reg(3), reg(4)), (42, 0x77, RSP));
        assert_eq!(fixture.emu_u64(offset_of!(x64emu_s, ip)), CALL_END + 2);
        drop(fixture);
        Fixture::complete();
    }

    #[test]
    fn unregistered_wrapper_takes_the_int3_gate() {
        if Fixture::child("gate::bridge::unregistered_wrapper_takes_the_int3_gate") {
            return;
        }
        let mut fixture = Fixture::new();
        let (enter, input) = fixture.bridge(false, &[ADD_X0_X0_X1, RET]);
        let mut actual = input.clone();
        let Stop::Fault(fault) = fixture.execute(&enter, &mut actual) else {
            panic!("the INT3 gate must resume the A64 gate BRK: {actual:?}")
        };
        assert_eq!(fault.signal(), libc::SIGTRAP);
        assert_eq!(actual.gpr[..2], [Xta64Exit::Breakpoint as u64, 0]);
        assert_eq!(fixture.emu_u64(offset_of!(x64emu_s, ip)), BRIDGE + 1);
        assert_eq!(fixture.emu_u64(offset_of!(x64emu_s, regs) + 56), 40, "RDI");
        drop(fixture);
        Fixture::complete();
    }
}
