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
fn thread_messages_skip_the_reserved_syscall_slot() {
    let mut input = configuration(129);
    input.syscall_stub_address = input.sysmsg_stack + input.per_thread_memory;
    input.validate_hosted().unwrap();
    let offset = input.shared_stack_offset + input.message_offset;
    assert_eq!(
        input.message_address(0).unwrap(),
        input.sysmsg_stack + offset
    );
    assert!(input.message_address(1).is_err());
    assert_eq!(
        input.message_address(128).unwrap(),
        input.context_queue - input.per_thread_memory + offset
    );
    assert!(input.message_address(129).is_err());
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
