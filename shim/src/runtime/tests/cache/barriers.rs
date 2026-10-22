use super::*;

#[test]
fn translated_barriers_execute_and_return_the_expected_cold_boundary() {
    native::require_support();
    let window = window();
    let mut thread = ExecutionThread::new().unwrap();
    for (word, exit) in [
        (0xd503_3bbfu32, ExitKind::Fallthrough), // DMB ISH
        (0xd503_3f9f, ExitKind::Fallthrough),    // DSB SY
        (0xd503_3b9f, ExitKind::Fallthrough),    // DSB ISH
        (0xd503_3fdf, ExitKind::InstructionSync),
    ] {
        let code = executable(Isa::A64, &word.to_le_bytes());
        let mut state = input();
        let expected = completed(&state, &window, exit, 4);
        assert_eq!(
            unsafe { thread.run(&code, &mut state, window.base()) }.unwrap(),
            Stop::Boundary(exit)
        );
        assert_eq!(state, expected, "{word:08x}");
    }
    eprintln!(
        "barriers: real DMB/DSB instructions fall through, real ISB returns InstructionSync; full Frame retained"
    );
}
