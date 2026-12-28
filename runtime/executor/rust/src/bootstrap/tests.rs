use super::*;

fn configuration(threads: u32) -> Bootstrap {
    Bootstrap {
        protocol_file_offset: PROTOCOL_ALIGN,
        memory_file_id: 3,
        memory_descriptor_id: 1,
        deep_sleep_ticks: 1,
        maximum_threads: threads,
        ..Bootstrap::default()
    }
}

#[test]
fn valid_layout_and_thread_ids_match_protocol_bounds() {
    let input = configuration(128);
    input.validate().unwrap();
    assert_eq!(input.stub_range(), STUB_START..STUB_END);
    input.validate_thread_id(0).unwrap();
    input.validate_thread_id(127).unwrap();
    assert!(input.validate_thread_id(128).is_err());

    // 单核模式允许 deep_sleep_ticks == 0 关闭自旋。
    let mut single_cpu = configuration(1);
    single_cpu.deep_sleep_ticks = 0;
    single_cpu.validate().unwrap();
}

#[test]
fn invalid_runtime_bootstrap_parameters_are_rejected() {
    for change in [
        |v: &mut Bootstrap| v.maximum_threads = 0,
        |v: &mut Bootstrap| v.maximum_threads = 129,
        |v: &mut Bootstrap| v.protocol_file_offset = !(PROTOCOL_ALIGN - 1),
        |v: &mut Bootstrap| v.protocol_file_offset = GUEST_PAGE_SIZE,
        |v: &mut Bootstrap| v.protocol_file_offset = 1,
        |v: &mut Bootstrap| v.minimum_capacity = GUEST_PAGE_SIZE,
        |v: &mut Bootstrap| v.minimum_capacity = Bootstrap::STUB_START + PROTOCOL_ALIGN,
        |v: &mut Bootstrap| v.memory_file_id = -1,
        |v: &mut Bootstrap| v.memory_descriptor_id = 0,
        |v: &mut Bootstrap| v.thread_priority = 21,
    ] {
        let mut input = configuration(3);
        change(&mut input);
        assert!(input.validate().is_err(), "{input:?}");
    }
}

#[test]
fn process_priority_validation_enforces_demote_only_bounds() {
    let mut cfg = configuration(2);
    cfg.thread_priority = -2;
    assert_eq!(cfg.base_nice(), -2);
    cfg.validate_process_priority(-2).unwrap();
    cfg.validate_process_priority(0).unwrap();
    cfg.validate_process_priority(19).unwrap();
    assert_eq!(
        cfg.validate_process_priority(-3),
        Err(LayoutError::ProcessPriority {
            nice: -3,
            min_nice: -2,
            max_nice: 19,
        })
    );
    assert_eq!(
        cfg.validate_process_priority(20),
        Err(LayoutError::ProcessPriority {
            nice: 20,
            min_nice: -2,
            max_nice: 19,
        })
    );

    cfg.thread_priority = 20;
    assert_eq!(cfg.base_nice(), 19);
    cfg.validate_process_priority(19).unwrap();
    assert!(cfg.validate_process_priority(18).is_err());
}
