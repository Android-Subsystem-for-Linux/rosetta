//! PSTATE carrier 的纯恢复验证；不据此宣称 DIT 等非 NZCV 执行效果已实现。

#[path = "pstate/completion.rs"]
mod completion;
#[path = "pstate/x64.rs"]
mod x64;

use shim::target::{A64Features, Target};
use shim::{
    backend::{Artifact, Compiler},
    recovery::NativeState,
    source::{Isa, Source},
    state::Frame,
};

fn artifact(isa: Isa, bytes: &[u8]) -> Artifact {
    Compiler::compile(
        Source::new(isa, 0x1000, bytes).unwrap(),
        Target::new(
            A64Features::new(false, false),
            A64Features::new(false, false),
        )
        .unwrap()
        .with_x64_address_width(shim::target::X64AddressWidth::Bits48),
    )
    .unwrap()
}

fn native(saved: &Frame, flags: u64) -> NativeState {
    NativeState {
        gpr: saved.gpr,
        sp: 0x1234_0000,
        pc: 0x5678_0000,
        flags,
        q: saved.q,
        fpcr: saved.fpcr,
        fpsr: saved.fpsr,
        syndrome: None,
    }
}

#[test]
fn ordinary_recovery_keeps_every_unmanaged_guest_bit_without_importing_host_bits() {
    assert_eq!(Frame::NZCV_MASK, 0xf000_0000);
    let code = artifact(Isa::A64, &0xaa01_03e0u32.to_le_bytes()); // mov x0,x1
    let point = &code.state_points()[0];
    assert!(
        code.layouts()[point.layout as usize]
            .complete_binary
            .is_none()
    );
    for bit in 0..64 {
        for nzcv in 0u64..16 {
            for host_unmanaged in [0, !Frame::NZCV_MASK] {
                let mut saved = Frame::new(Isa::A64);
                saved.flags = (1u64 << bit) | 0x5000_0000;
                let host = native(&saved, host_unmanaged | (nzcv << 28));
                let recovered = code.recover(point.start, &host, &saved, false).unwrap();
                assert_eq!(recovered.flags & Frame::NZCV_MASK, nzcv << 28);
                assert_eq!(
                    recovered.flags & !Frame::NZCV_MASK,
                    saved.flags & !Frame::NZCV_MASK,
                    "guest bit {bit}, NZCV={nzcv:x}, host={:#x}",
                    host.flags
                );
                assert_eq!(saved.flags, (1u64 << bit) | 0x5000_0000);
            }
        }
    }
    let mut saved = Frame::new(Isa::A64);
    saved.flags = !Frame::NZCV_MASK;
    let recovered = code
        .recover(point.start, &native(&saved, 0), &saved, false)
        .unwrap();
    assert_eq!(recovered.flags, saved.flags);
}
