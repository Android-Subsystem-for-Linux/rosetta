//! A64 的 NZCV 合并不能改变独立的 x64 RFLAGS 物化路径。

use super::*;

#[test]
fn x64_binary_completion_preserves_control_flags_and_ignores_host_pstate() {
    let code = artifact(Isa::X64, &[0x48, 0x01, 0xd8]); // add rax,rbx
    let point = &code.state_points()[0];
    assert!(
        code.layouts()[point.layout as usize]
            .complete_binary
            .is_some()
    );
    for host_flags in [0, u64::MAX, 0xa120_1000] {
        let mut saved = Frame::new(Isa::X64);
        saved.flags = 0x202;
        saved.gpr[0] = u64::MAX;
        saved.gpr[3] = 1;
        let result = code
            .recover(point.start, &native(&saved, host_flags), &saved)
            .unwrap();
        assert_eq!(result.gpr[0], 0);
        assert_eq!(result.flags, 0x257);
        assert_eq!(result.deferred, [0; 4]);
    }
}

#[test]
fn ordinary_x64_recovery_uses_native_deferred_operands_not_a64_nzcv() {
    let code = artifact(Isa::X64, &[0x48, 0x89, 0xd8]); // mov rax,rbx
    let point = &code.state_points()[0];
    assert!(
        code.layouts()[point.layout as usize]
            .complete_binary
            .is_none()
    );
    let mut saved = Frame::new(Isa::X64);
    saved.flags = 0x202;
    for host_flags in [0, u64::MAX, 0xa120_1000] {
        let mut host = native(&saved, host_flags);
        host.gpr[19..23].copy_from_slice(&[u64::MAX, 1, 0, 9]);
        let result = code.recover(point.start, &host, &saved).unwrap();
        assert_eq!(result.flags, 0x257);
        assert_eq!(result.deferred, [0; 4]);
    }
}
