use shim::{
    frontend::{self, DecodeError},
    ir::{Operation, Register},
    target::A64Features,
};

#[test]
fn counter_reads_use_the_actual_rt_including_reserved_gprs_and_xzr() {
    for base in [0xd53b_e000u32, 0xd53b_e040] {
        for rt in 0..32 {
            let word = base | rt;
            let register = if rt == 31 {
                Register::Zero
            } else {
                Register::Gpr(rt as u8)
            };
            assert_eq!(
                frontend::a64::decode(&word.to_le_bytes(), 0x1000, A64Features::new(false, false))
                    .unwrap()
                    .operation,
                Operation::A64 {
                    word,
                    registers: [Some(register), None, None, None],
                    reads: 0,
                    writes: 1,
                }
            );
        }
    }
}

#[test]
fn counter_support_does_not_enable_writes_timer_control_or_pmu_access() {
    for word in [
        0xd51b_e000u32,
        0xd51b_e040,
        0xd53b_e320,
        0xd51b_e320,
        0xd53b_9d00,
    ] {
        assert!(matches!(
            frontend::a64::decode(&word.to_le_bytes(), 0x1000, A64Features::new(false, false)),
            Err(DecodeError::Unsupported { .. } | DecodeError::Invalid { .. })
        ));
    }
}
