use super::*;

#[test]
fn zva_zeros_only_the_native_naturally_aligned_block() {
    native::require_support();
    let window = window();
    let (_, dczid) = native::geometry();
    assert_eq!(dczid & 16, 0, "native DC ZVA is prohibited");
    let bytes = 4usize << (dczid & 15);
    assert!(bytes <= 2048 && window.base().is_multiple_of(bytes as u64));
    let mut thread = ExecutionThread::new().unwrap();
    let mut cases = 0;
    for rt in 0..32u8 {
        for delta in [0, 1, bytes - 1] {
            if rt == 31 && delta != 0 {
                continue;
            }
            let logical = if rt == 31 {
                0
            } else {
                window.page_size() + delta
            };
            initialize(&window);
            let mut expected_bytes = contents(&window);
            let start = logical & !(bytes - 1);
            expected_bytes[start..start + bytes].fill(0);
            unsafe { native::operation(CacheOp::Zero, window.base() + logical as u64) };
            assert_eq!(
                contents(&window),
                expected_bytes,
                "native ZVA logical={logical}"
            );
            initialize(&window);
            let code = executable(Isa::A64, &(0xd50b_7420u32 | u32::from(rt)).to_le_bytes());
            let mut state = input();
            if rt != 31 {
                state.gpr[usize::from(rt)] = logical as u64;
            }
            let expected = completed(&state, &window, ExitKind::Fallthrough, 4);
            assert_eq!(
                unsafe { thread.run(&code, &mut state, window.base()) }.unwrap(),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_eq!(state, expected, "DC ZVA Xt={rt} logical={logical}");
            assert_eq!(
                contents(&window),
                expected_bytes,
                "DBT DC ZVA Xt={rt} logical={logical}"
            );
            cases += 1;
        }
    }
    eprintln!(
        "DC ZVA: {cases} native/DBT cases, exact {bytes}-byte block and all surrounding bytes checked"
    );
}
