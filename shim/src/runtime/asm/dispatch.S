// Private native ABI: canonical A64 guest bank, x27=window, x28=Frame.
// x16/x17 are scratch. Keep every other guest value live across a cache hit.
// This helper stays outside all Artifact ranges; a control signal leaves sticky
// pending until the fully restored target chain prefix can handle it precisely.
.text
.p2align 4
.global shim_native_dispatch
.hidden shim_native_dispatch
.type shim_native_dispatch, %function
shim_native_dispatch:
    hint #38
    sub sp, sp, #96
    stp x0, x1, [sp, #0]
    stp x2, x3, [sp, #16]
    stp x4, x30, [sp, #32]
    stp q0, q1, [sp, #48]
    mrs x0, nzcv
    str x0, [sp, #80]

    ldr x0, [x28, #{frame_pc}]
    ldr x1, [x28, #{frame_host_sp}]
    ldr x1, [x1, #{control_slot}]
    ldr x1, [x1, #{control_cache}]
    lsr x2, x0, #2
    and x2, x2, #{cache_slot_mask}
    add x1, x1, #{cache_slots}
    add x1, x1, x2, lsl #3
    ldar x16, [x1]
    cbz x16, .Lnative_miss
    ldr x1, [x16, #{native_pc}]
    cmp x0, x1
    b.ne .Lnative_miss

    ldr x17, [x16, #{native_segments}]
    ldr x0, [x16, #{native_count}]
    mov x1, #{segment_size}
    madd x0, x0, x1, x17
    str x0, [sp, #88]
.Lnative_segment:
    ldp x0, x1, [x17, #{segment_start}]
    ldr x2, [x17, #{segment_length}]
    add x0, x27, x0
    // The exact hand-written leaf preserves x16/x17. General C ABI callees
    // do not. Source faults use the exact source-load PC fixup and return -1.
    bl shim_source_compare
    cbnz w0, .Lnative_miss
    add x17, x17, #{segment_size}
    ldr x0, [sp, #88]
    cmp x17, x0
    b.ne .Lnative_segment

    ldr x0, [x28, #{frame_host_sp}]
    ldr x0, [x0, #{control_slot}]
    ldr x1, [x0, #{control_cache}]
    add x1, x1, #{cache_epoch}
    // Header Acquire precedes epoch Acquire: this includes its publication.
    ldar x2, [x1]
    ldr x3, [x0, #{control_seen}]
    cmp x2, x3
    b.eq .Lnative_synchronized
    isb
    // Record only the epoch read before ISB, never a later publication.
    str x2, [x0, #{control_seen}]
.Lnative_synchronized:
    ldr x1, [x0, #{control_current}]
    sub x2, x16, #{executable_native}
    stlr x2, [x1]
    ldr x17, [x16, #{native_chain_pc}]
    b .Lnative_restore
.Lnative_miss:
    // The source exit is already complete, including its real target/LR.
    // Normal leave saves the complete bank and publishes the original event.
    ldr x17, [x28, #{frame_entry}]
.Lnative_restore:
    ldr x0, [sp, #80]
    msr nzcv, x0
    ldp q0, q1, [sp, #48]
    ldp x4, x30, [sp, #32]
    ldp x2, x3, [sp, #16]
    ldp x0, x1, [sp, #0]
    add sp, sp, #96
    br x17
.size shim_native_dispatch, .-shim_native_dispatch
.global shim_native_dispatch_end
.hidden shim_native_dispatch_end
shim_native_dispatch_end:
