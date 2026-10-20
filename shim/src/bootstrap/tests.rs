use super::*;
use prost::Message;

fn configuration() -> Bootstrap {
    let start = 1u64 << 47;
    Bootstrap {
        stub_start: start,
        stub_end: start + 0x102_a000,
        sysmsg_stack: start + 0x8000,
        maximum_threads: 3,
        per_thread_memory: 0x8000,
        shared_stack_offset: 0x4000,
        message_offset: 0x3000,
        context_queue: start + 0x20000,
        spinning_queue: start + 0x29000,
        context_region: start + 0x2a000,
        syscall_stub_address: start + 0x18000,
        syscall_file_offset: 0x2000,
        memory_file_id: 3,
        memory_descriptor_id: 1,
        deep_sleep_ticks: 1,
        ..Bootstrap::default()
    }
}

#[test]
fn current_hosted_geometry_accepts_all_thread_slots_and_zero_initial_capacity() {
    let mut input = configuration();
    for id in 0..input.maximum_threads {
        input.syscall_stub_address = input.sysmsg_stack + u64::from(id) * input.per_thread_memory;
        assert_eq!(input.validate_geometry(), Ok(()));
    }
    input.minimum_capacity = 1 << 40;
    assert_eq!(input.validate_geometry(), Ok(()));
    assert!(Bootstrap::decode([0x80].as_slice()).is_err());
}

#[test]
fn malformed_or_overflowing_geometry_is_rejected_before_mapping() {
    for change in [
        |v: &mut Bootstrap| v.stub_end = v.stub_start,
        |v: &mut Bootstrap| v.stub_start += 1,
        |v: &mut Bootstrap| v.maximum_threads = 0,
        |v: &mut Bootstrap| v.per_thread_memory = !4095,
        |v: &mut Bootstrap| v.sysmsg_stack = v.stub_start - 4096,
        |v: &mut Bootstrap| v.syscall_stub_address = v.context_queue,
        |v: &mut Bootstrap| v.syscall_stub_address += 4096,
        |v: &mut Bootstrap| v.shared_stack_offset = u64::MAX,
        |v: &mut Bootstrap| v.message_offset = v.per_thread_memory,
        |v: &mut Bootstrap| v.context_queue = v.spinning_queue,
        |v: &mut Bootstrap| v.context_region = v.stub_end,
        |v: &mut Bootstrap| v.context_queue += 1,
        |v: &mut Bootstrap| v.memory_file_id = -1,
        |v: &mut Bootstrap| v.memory_descriptor_id = 0,
        |v: &mut Bootstrap| v.syscall_file_offset += 1,
        |v: &mut Bootstrap| v.minimum_capacity = 1,
        |v: &mut Bootstrap| v.deep_sleep_ticks = 0,
        |v: &mut Bootstrap| v.thread_priority = 21,
    ] {
        let mut input = configuration();
        change(&mut input);
        assert!(input.validate_geometry().is_err(), "{input:?}");
    }
}
