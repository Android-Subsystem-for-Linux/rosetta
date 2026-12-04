use super::*;

fn configuration(threads: u32) -> Bootstrap {
    Bootstrap {
        syscall_file_offset: 0x2000,
        syscall_sysmsg_id: 0,
        memory_file_id: 3,
        memory_descriptor_id: 1,
        deep_sleep_ticks: 1,
        maximum_threads: threads,
        ..Bootstrap::default()
    }
}

#[test]
fn derived_layout_and_thread_messages_skip_the_reserved_syscall_slot() {
    let mut input = configuration(129);
    input.syscall_sysmsg_id = 1;
    input.validate().unwrap();
    assert_eq!(
        input.syscall_stub_address(),
        SYSTRAP_HOSTED_SYSMSG_STACK + PER_THREAD_MEMORY
    );
    assert_eq!(
        input.message_address(0).unwrap(),
        SYSTRAP_HOSTED_SYSMSG_STACK + MESSAGE_OFFSET_IN_SLOT
    );
    assert!(input.message_address(1).is_err());
    assert_eq!(
        input.message_address(128).unwrap(),
        input.context_queue() - PER_THREAD_MEMORY + MESSAGE_OFFSET_IN_SLOT
    );
    assert!(input.message_address(129).is_err());
    assert!(input.context_queue() < input.context_region());
    assert!(input.context_region() < input.stub_range().end);
}

#[test]
fn invalid_runtime_bootstrap_parameters_are_rejected() {
    for change in [
        |v: &mut Bootstrap| v.maximum_threads = 1,
        |v: &mut Bootstrap| v.maximum_threads = 130,
        |v: &mut Bootstrap| v.syscall_sysmsg_id = v.maximum_threads,
        |v: &mut Bootstrap| v.syscall_file_offset = !4095,
        |v: &mut Bootstrap| v.syscall_file_offset = 1,
        |v: &mut Bootstrap| v.minimum_capacity = Bootstrap::STUB_START + PAGE,
        |v: &mut Bootstrap| v.memory_file_id = -1,
        |v: &mut Bootstrap| v.memory_descriptor_id = 0,
        |v: &mut Bootstrap| v.deep_sleep_ticks = 0,
        |v: &mut Bootstrap| v.thread_priority = 21,
    ] {
        let mut input = configuration(3);
        change(&mut input);
        assert!(input.validate().is_err(), "{input:?}");
    }
}
