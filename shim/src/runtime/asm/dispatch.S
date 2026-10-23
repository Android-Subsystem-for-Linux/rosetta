// Private native ABI: canonical A64 guest bank, x27=window, x28=Frame.
// x16=NativeControl from the source exit stub, x17 scratch. Every other guest
// value stays live across a hit. This helper is outside all Artifact ranges; a
// control signal leaves sticky pending until the target prefix handles it.
//
// A hit only needs the slot tag and this thread's session stamp. The full
// source comparison and the publication ISB run once per target per session;
// every source change visible to A64 guests ends the session in Rust first.
.text
.p2align 4
.global shim_native_dispatch
.hidden shim_native_dispatch
.type shim_native_dispatch, %function
shim_native_dispatch:
    hint #38
    stp x0, x1, [sp, #-16]!
    ldr x0, [x28, #{frame_pc}]
    ldr x17, [x16, #{control_cache}]
    ubfx x1, x0, #2, #{cache_slot_bits}
    add x17, x17, #{cache_slots}
    add x17, x17, x1, lsl #3
    ldar x17, [x17]
    cbz x17, .Lnative_miss
    ldr x1, [x17, #{native_pc}]
    eor x1, x1, x0
    cbnz x1, .Lnative_miss
    // Flag-free checks: NZCV and the vector bank stay guest-owned on a hit.
    ubfx x1, x0, #2, #{cache_slot_bits}
    ldr x0, [x16, #{control_stamps}]
    add x0, x0, x1, lsl #4
    ldp x0, x1, [x0]
    eor x0, x0, x17
    cbnz x0, .Lnative_verify
    ldr x0, [x16, #{control_session}]
    eor x1, x1, x0
    cbnz x1, .Lnative_verify
.Lnative_verified:
    // Only this thread's signal handler reads the owner: program order suffices.
    ldr x0, [x16, #{control_current}]
    sub x1, x17, #{executable_native}
    str x1, [x0]
    ldr x17, [x17, #{native_chain_pc}]
    ldp x0, x1, [sp], #16
    // Target prefix ABI: x16 still holds this call's NativeControl.
    br x17
.Lnative_miss:
    // The source exit is already complete, including its real target/LR.
    // Normal leave saves the complete bank and publishes the original event.
    ldr x17, [x28, #{frame_entry}]
    ldp x0, x1, [sp], #16
    br x17

.Lnative_verify:
    // Cold per session: x16=control, x17=header; x0/x1 are saved above.
    sub sp, sp, #96
    stp x2, x3, [sp, #0]
    stp x4, x30, [sp, #16]
    stp q0, q1, [sp, #32]
    mrs x0, nzcv
    stp x0, x16, [sp, #64]
    ldr x1, [x17, #{native_segments}]
    ldr x0, [x17, #{native_count}]
    mov x2, #{segment_size}
    madd x0, x0, x2, x1
    stp x17, x0, [sp, #80]
    mov x17, x1
.Lnative_segment:
    ldp x0, x1, [x17, #{segment_start}]
    ldr x2, [x17, #{segment_length}]
    add x0, x27, x0
    // The exact hand-written leaf preserves x16/x17. General C ABI callees
    // do not. Source faults use the exact source-load PC fixup and return -1.
    bl shim_source_compare
    cbnz w0, .Lnative_verify_miss
    add x17, x17, #{segment_size}
    ldr x0, [sp, #88]
    cmp x17, x0
    b.ne .Lnative_segment

    ldp x0, x16, [sp, #64]
    ldr x17, [sp, #80]
    ldr x1, [x16, #{control_cache}]
    add x1, x1, #{cache_epoch}
    // Header Acquire precedes epoch Acquire: this includes its publication.
    ldar x2, [x1]
    ldr x3, [x16, #{control_seen}]
    cmp x2, x3
    b.eq .Lnative_synchronized
    isb
    // Record only the epoch read before ISB, never a later publication.
    str x2, [x16, #{control_seen}]
.Lnative_synchronized:
    // The stamp also proves this thread synchronized after the publication.
    ldr x1, [x28, #{frame_pc}]
    ubfx x1, x1, #2, #{cache_slot_bits}
    ldr x2, [x16, #{control_stamps}]
    add x2, x2, x1, lsl #4
    ldr x3, [x16, #{control_session}]
    stp x17, x3, [x2]
    msr nzcv, x0
    ldp q0, q1, [sp, #32]
    ldp x4, x30, [sp, #16]
    ldp x2, x3, [sp, #0]
    add sp, sp, #96
    b .Lnative_verified
.Lnative_verify_miss:
    ldr x0, [sp, #64]
    msr nzcv, x0
    ldp q0, q1, [sp, #32]
    ldp x4, x30, [sp, #16]
    ldp x2, x3, [sp, #0]
    add sp, sp, #96
    b .Lnative_miss
.size shim_native_dispatch, .-shim_native_dispatch
.global shim_native_dispatch_end
.hidden shim_native_dispatch_end
shim_native_dispatch_end:
