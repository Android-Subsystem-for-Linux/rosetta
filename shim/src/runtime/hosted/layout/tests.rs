use super::*;

fn configuration(threads: u32) -> Bootstrap {
    let start = 1 << 47;
    let page = SYSTRAP_SYSCALL_STUB_MESSAGE_OFFSET as u64;
    let per_thread = SYSMSG__PER_THREAD_MEM_SIZE as u64;
    let stack = start + per_thread;
    let queue = stack + u64::from(threads) * per_thread;
    let spinning = queue + (CONTEXT_QUEUE_SIZE as u64).div_ceil(page) * page;
    let contexts = spinning + SYSMSG__SPINNING_QUEUE_MEM_SIZE as u64;
    Bootstrap {
        stub_start: start,
        stub_end: contexts
            + SYSMSG__ALLOCATED_SIZEOF_THREAD_CONTEXT_STRUCT as u64
                * u64::from(SYSTRAP_MAX_CONTEXT_QUEUE_ENTRIES),
        context_queue: queue,
        spinning_queue: spinning,
        context_region: contexts,
        sysmsg_stack: stack,
        per_thread_memory: per_thread,
        shared_stack_offset: SYSMSG__PER_THREAD_SHARED_STACK_OFFSET as u64,
        message_offset: SYSMSG__MSG_OFFSET_FROM_SHARED_STACK as u64,
        syscall_stub_address: stack,
        memory_file_id: 3,
        memory_descriptor_id: 1,
        deep_sleep_ticks: 1,
        maximum_threads: threads,
        ..Bootstrap::default()
    }
}

#[test]
fn all_syscall_slots_are_excluded_from_thread_messages() {
    let mut input = configuration(129);
    for syscall in 0..input.maximum_threads {
        input.syscall_stub_address =
            input.sysmsg_stack + u64::from(syscall) * input.per_thread_memory;
        input.validate_hosted().unwrap();
        assert_eq!(input.syscall_slot(), syscall);
        for id in 0..input.maximum_threads {
            if id == syscall {
                assert!(input.message_address(id).is_err());
            } else {
                let message = input.message_address(id).unwrap();
                let slot = input.sysmsg_stack + u64::from(id) * input.per_thread_memory;
                assert_eq!(
                    message,
                    slot + input.shared_stack_offset + input.message_offset
                );
                assert!(message + MSG_SIZE as u64 <= slot + input.per_thread_memory);
            }
        }
    }
    assert!(input.message_address(input.maximum_threads).is_err());
    input.minimum_capacity = input.stub_start;
    input.validate_hosted().unwrap();
    configuration(2).validate_hosted().unwrap();
}

#[test]
fn geometry_must_cover_complete_queue_and_all_context_slots() {
    let mut queue = configuration(3);
    let page = SYSTRAP_SYSCALL_STUB_MESSAGE_OFFSET as u64;
    queue.spinning_queue = queue.context_queue + (CONTEXT_QUEUE_SIZE as u64 / page) * page;
    assert!(queue.validate_geometry().is_ok());
    assert!(queue.validate_hosted().is_err());

    let mut contexts = configuration(3);
    contexts.stub_end -= page;
    assert!(contexts.validate_geometry().is_ok());
    assert!(contexts.validate_hosted().is_err());
}

#[test]
fn hosted_contract_rejects_incompatible_offsets_limits_and_file_overflow() {
    for change in [
        |input: &mut Bootstrap| input.shared_stack_offset -= 4096,
        |input: &mut Bootstrap| input.message_offset -= 4096,
        |input: &mut Bootstrap| input.minimum_capacity = input.stub_start + 4096,
        |input: &mut Bootstrap| input.syscall_file_offset = !4095,
    ] {
        let mut input = configuration(3);
        change(&mut input);
        assert!(input.validate_geometry().is_ok());
        assert!(input.validate_hosted().is_err(), "{input:?}");
    }
    for threads in [1, 130] {
        let input = configuration(threads);
        assert!(input.validate_geometry().is_ok());
        assert!(input.validate_hosted().is_err());
    }
    let mut input = configuration(3);
    let added = u64::from(input.maximum_threads) * input.per_thread_memory;
    input.per_thread_memory *= 2;
    input.context_queue += added;
    input.spinning_queue += added;
    input.context_region += added;
    input.stub_end += added;
    assert!(input.validate_geometry().is_ok());
    assert!(input.validate_hosted().is_err());
}

#[test]
fn message_address_reports_integer_overflow() {
    let mut input = configuration(3);
    input.sysmsg_stack = u64::MAX - 4095;
    assert!(input.message_address(0).is_err());
    input.per_thread_memory = u64::MAX;
    assert!(input.message_address(2).is_err());
}
