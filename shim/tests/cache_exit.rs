use shim::{
    backend::Compiler,
    ir::{ExitKind, Register},
    recovery::{NativeState, Pc},
    source::{Isa, Source},
    state::Frame,
    target::{A64Features, Target},
};

#[test]
fn typed_cache_exit_preserves_each_rt_and_retries_uncommitted_ic() {
    for rt in 0..32u8 {
        let address = if rt == 31 {
            Register::Zero
        } else {
            Register::Gpr(rt)
        };
        let kind = ExitKind::CacheInvalidate { address };
        let encoded = kind.encode(4);
        assert_eq!(encoded, 8 | (4 << 8) | (u64::from(rt) << 16));
        assert_eq!(ExitKind::decode(encoded).unwrap(), (kind, 4));
        assert_eq!(ExitKind::recover_pc(encoded, 0x1004).unwrap(), 0x1000);
        for length in [0, 1, 3, 5, 15, 16, 255] {
            assert!(ExitKind::decode(kind.encode(length)).is_err());
        }
        for bit in 21..64 {
            assert!(ExitKind::decode(encoded | (1 << bit)).is_err());
        }
    }
    for address in [Register::Sp, Register::Gpr(31), Register::Gpr(255)] {
        assert!(ExitKind::decode(ExitKind::CacheInvalidate { address }.encode(4)).is_err());
    }
    for kind in [
        ExitKind::Fallthrough,
        ExitKind::Jump,
        ExitKind::Call,
        ExitKind::Return,
        ExitKind::Syscall,
        ExitKind::InstructionSync,
        ExitKind::StackAlignment,
        ExitKind::UndefinedInstruction,
    ] {
        assert!(ExitKind::decode(kind.encode(4) | (1 << 16)).is_err());
    }
}

#[test]
fn protected_address_registers_survive_the_ic_preparation_and_access() {
    let features = A64Features::new(false, false);
    let target = Target::new(features, features).unwrap();
    for rt in [0, 16, 17, 18, 27, 28, 30] {
        let word = 0xd50b_7520u32 | rt;
        let artifact = Compiler::compile(
            Source::new(Isa::A64, 0x1000, word.to_le_bytes().as_slice()).unwrap(),
            target,
        )
        .unwrap();
        let mut saved = Frame::new(Isa::A64);
        saved.pc = 0x1000;
        saved.gpr = std::array::from_fn(|index| 0x1234_0000 + index as u64 * 0x100);
        let mut native = NativeState {
            gpr: saved.gpr,
            sp: 0,
            pc: 0,
            flags: 0,
            q: saved.q,
            fpcr: 0,
            fpsr: 0,
            syndrome: None,
        };
        for register in [16, 17, 18, 27, 28] {
            native.gpr[register] = 0xdead_0000 + register as u64;
        }
        let first_exit = artifact
            .state_points()
            .iter()
            .find(|point| point.pc == Pc::Exit)
            .unwrap()
            .start;
        for offset in (0..first_exit).step_by(4) {
            let restored = artifact.recover(offset, &native, &saved, false).unwrap();
            assert_eq!(restored.pc, 0x1000, "Rt={rt} offset={offset}");
            assert_eq!(restored.gpr, saved.gpr);
        }
    }
}
