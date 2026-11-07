//! 使用实际 A64 调用保存约定反复进入 x64；轮数可供外部采样调整，测试本身不计时。
use super::*;
use dynasmrt::{DynasmApi, VecAssembler, aarch64::Aarch64Relocation, dynasm};

struct Program;

impl Program {
    const GATE: u64 = REMOTE;
    const CONTINUE: u64 = ENTER + 16;

    fn caller() -> Vec<u8> {
        let mut code = VecAssembler::<Aarch64Relocation>::new(0);
        dynasm!(code; .arch aarch64; mov x0, x20; mov x1, x21; mov x2, x22);
        code.push_u32(Fixture::branch(ENTER + 12, Self::GATE, true));
        code.finalize().unwrap()
    }

    fn continuation() -> Vec<u8> {
        let mut code = VecAssembler::<Aarch64Relocation>::new(0);
        dynasm!(code; .arch aarch64; subs x19, x19, #1);
        let delta = ((ENTER as i64 - (Self::CONTINUE + 4) as i64) / 4) as u32;
        code.push_u32(0x5400_0001 | ((delta & 0x7ffff) << 5)); // B.NE ENTER.
        code.push_u32(BRK);
        code.finalize().unwrap()
    }

    fn gate() -> (Vec<u8>, Vec<u8>) {
        let mut enter = VecAssembler::<Aarch64Relocation>::new(0);
        dynasm!(enter; .arch aarch64
            ; stp x29, x30, [sp, #-176]!
            ; mov x29, sp
            ; stp x19, x20, [sp, #16]
            ; stp x21, x22, [sp, #32]
            ; stp x23, x24, [sp, #48]
            ; stp x25, x26, [sp, #64]
            ; stp x27, x28, [sp, #80]
            ; stp d8, d9, [sp, #96]
            ; stp d10, d11, [sp, #112]
            ; stp d12, d13, [sp, #128]
            ; stp d14, d15, [sp, #144]
        );
        enter.push_u32(0xd53b_4409); // MRS x9, FPCR.
        dynasm!(enter; .arch aarch64; stp x9, x18, [sp, #160]);
        enter.push_u32(HLT_ENTER);
        let mut leave = VecAssembler::<Aarch64Relocation>::new(0);
        dynasm!(leave; .arch aarch64; ldp x9, x18, [sp, #160]);
        leave.push_u32(0xd51b_4409); // MSR FPCR, x9.
        dynasm!(leave; .arch aarch64
            ; ldp d14, d15, [sp, #144]
            ; ldp d12, d13, [sp, #128]
            ; ldp d10, d11, [sp, #112]
            ; ldp d8, d9, [sp, #96]
            ; ldp x27, x28, [sp, #80]
            ; ldp x25, x26, [sp, #64]
            ; ldp x23, x24, [sp, #48]
            ; ldp x21, x22, [sp, #32]
            ; ldp x19, x20, [sp, #16]
            ; ldp x29, x30, [sp], #176
            ; ret
        );
        (enter.finalize().unwrap(), leave.finalize().unwrap())
    }

    fn publish(fixture: &mut Fixture, pc: u64, bytes: Vec<u8>) -> Arc<Executable> {
        assert_eq!(
            rustix::io::pwrite(&fixture.file, &bytes, pc).unwrap(),
            bytes.len()
        );
        let source = Source::new(Isa::A64, pc, bytes).unwrap();
        fixture.install(Compiler::compile(source, target()).unwrap())
    }

    fn run(rounds: u64) {
        let mut fixture = Fixture::new();
        fixture.x64emu(0);
        let stack = CAPACITY as u64 - PAGE;
        // SAFETY: 尚未入场；文件覆盖该页，夹具独占地址空间。
        unsafe {
            fixture.space.map([
                stack,
                PAGE,
                (libc::PROT_READ | libc::PROT_WRITE) as u64,
                (libc::MAP_FIXED | libc::MAP_SHARED) as u64,
                7,
                stack,
            ])
        }
        .unwrap();
        let (enter, leave) = Self::gate();
        let resume = Self::GATE + enter.len() as u64;
        Self::publish(&mut fixture, Self::GATE, enter);
        Self::publish(&mut fixture, resume, leave);
        Self::publish(&mut fixture, Self::CONTINUE, Self::continuation());
        fixture.publish_x64(X64, &X64_CODE);
        fixture.publish_x64(X64 + X64_CODE.len() as u64, &[0xeb, 0xf8]); // JMP X64.
        let caller = Self::publish(&mut fixture, ENTER, Self::caller());
        let mut input = fixture.gate_input();
        input.gpr[19] = rounds;
        input.gpr[20] = EMU;
        input.gpr[21] = 0;
        input.gpr[22] = crate::xta64::Xta64Options::BOX64_DEFAULT.to_register();
        let mut actual = input.clone();
        let Stop::Fault(fault) = fixture.execute(&caller, &mut actual) else {
            panic!("switch loop did not reach its final BRK")
        };
        assert_eq!(fault.signal(), libc::SIGTRAP);
        assert_eq!(actual.pc, Self::CONTINUE + 8);
        assert_eq!(actual.isa(), Isa::A64);
        assert_eq!(actual.sp, input.sp);
        assert_eq!(actual.gpr[19], 0);
        assert_eq!(actual.gpr[20..23], input.gpr[20..23]);
        assert_eq!(fixture.emu_u64(offset_of!(x64emu_s, regs)), rounds);
        assert_eq!(
            fixture.emu_u64(offset_of!(x64emu_s, ip)),
            X64 + X64_CODE.len() as u64
        );
        eprintln!("switch rounds={rounds}, x64 increments={rounds}");
    }
}

#[test]
fn repeated_switches_preserve_caller_stack_and_callee_saved_registers() {
    let name = format!(
        "{}::repeated_switches_preserve_caller_stack_and_callee_saved_registers",
        module_path!().split_once("::native::").unwrap().1,
    );
    if Fixture::child(&name) {
        return;
    }
    let rounds = std::env::var("SHIM_SWITCH_ROUNDS")
        .map(|value| {
            value
                .parse::<u64>()
                .expect("SHIM_SWITCH_ROUNDS is a positive integer")
        })
        .unwrap_or(64);
    assert!(rounds > 0);
    Program::run(rounds);
    Fixture::complete();
}
