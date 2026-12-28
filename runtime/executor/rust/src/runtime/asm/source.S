// C ABI: x0 = actual source, x1 = immutable expected bytes, x2 = length.
// Return 0 when equal, 1 when different, -1 when a source load faults.
// Only the named source loads may use the signal fixup; expected-byte faults
// remain host faults. Caller-saved registers only, no stack or guest Frame.
// Private dispatcher ABI also relies on preserving x16/x17. This exact leaf
// clobbers x0..x4, q0/q1 and NZCV; it does not change FPCR/FPSR/DIT.
.text
.p2align 4
.global shim_source_compare
.hidden shim_source_compare
.type shim_source_compare, %function
shim_source_compare:
    hint #34
    cmp x2, #16
    b.lo 6f
.global shim_source_load16
.hidden shim_source_load16
shim_source_load16:
    ldr q0, [x0], #16
    ldr q1, [x1], #16
    eor v0.16b, v0.16b, v1.16b
    // Low eight result bytes cover every pair of the original sixteen bytes.
    // They are all zero iff the whole XOR is zero: exact equality, no hash.
    umaxp v0.16b, v0.16b, v0.16b
    fmov x3, d0
    cbnz x3, 5f
    sub x2, x2, #16
    cmp x2, #16
    b.hs shim_source_load16
6:
    cmp x2, #8
    b.lo 2f
.global shim_source_load8
.hidden shim_source_load8
shim_source_load8:
    ldr x3, [x0], #8
    ldr x4, [x1], #8
    cmp x3, x4
    b.ne 5f
    sub x2, x2, #8
2:
    cmp x2, #4
    b.lo 3f
.global shim_source_load4
.hidden shim_source_load4
shim_source_load4:
    ldr w3, [x0], #4
    ldr w4, [x1], #4
    cmp w3, w4
    b.ne 5f
    // After the 8-byte step fewer than 8 bytes remain: at most one 4-byte step.
    sub x2, x2, #4
3:
    cbz x2, 4f
.global shim_source_load1
.hidden shim_source_load1
shim_source_load1:
    ldrb w3, [x0], #1
    ldrb w4, [x1], #1
    cmp w3, w4
    b.ne 5f
    subs x2, x2, #1
    b.ne shim_source_load1
4:
    mov w0, #0
    ret
5:
    mov w0, #1
    ret
.size shim_source_compare, .-shim_source_compare

// C ABI: x0 = host destination, x1 = actual source, x2 = length.
// Return 0 after copying every byte, or the fault address from siginfo.
// The destination slice is valid for the entire call.
// Clobbers x0..x3, q0..q3 and NZCV.
.p2align 4
.global shim_source_copy
.hidden shim_source_copy
.type shim_source_copy, %function
shim_source_copy:
    hint #34
    cmp x2, #64
    b.lo 2f
.global shim_source_copy16
.hidden shim_source_copy16
shim_source_copy16:
1:
    ldp q0, q1, [x1], #32
    ldp q2, q3, [x1], #32
    stp q0, q1, [x0], #32
    stp q2, q3, [x0], #32
    sub x2, x2, #64
    cmp x2, #64
    b.hs 1b
2:
    cmp x2, #16
    b.lo 4f
3:
    ldr q0, [x1], #16
    str q0, [x0], #16
    sub x2, x2, #16
    cmp x2, #16
    b.hs 3b
4:
    cbz x2, 5f
.global shim_source_copy1
.hidden shim_source_copy1
shim_source_copy1:
6:
    ldrb w3, [x1], #1
    strb w3, [x0], #1
    subs x2, x2, #1
    b.ne 6b
5:
    mov w0, #0
    ret
.size shim_source_copy, .-shim_source_copy

// C ABI: x0 = actual guest destination, x1 = host source, x2 = length.
// Return 0 after storing every byte, or the fault address from siginfo.
// Bytes stored before the fault stay written.
// Clobbers x0..x3, q0..q3 and NZCV.
.p2align 4
.global shim_guest_write
.hidden shim_guest_write
.type shim_guest_write, %function
shim_guest_write:
    hint #34
    cmp x2, #64
    b.lo 2f
.global shim_guest_write16
.hidden shim_guest_write16
shim_guest_write16:
1:
    ldp q0, q1, [x1], #32
    ldp q2, q3, [x1], #32
    stp q0, q1, [x0], #32
    stp q2, q3, [x0], #32
    sub x2, x2, #64
    cmp x2, #64
    b.hs 1b
2:
    cmp x2, #16
    b.lo 4f
3:
    ldr q0, [x1], #16
    str q0, [x0], #16
    sub x2, x2, #16
    cmp x2, #16
    b.hs 3b
4:
    cbz x2, 5f
6:
    ldrb w3, [x1], #1
.global shim_guest_write1
.hidden shim_guest_write1
shim_guest_write1:
    strb w3, [x0], #1
    subs x2, x2, #1
    b.ne 6b
5:
    mov w0, #0
    ret
.size shim_guest_write, .-shim_guest_write

.global shim_copy_fault
.hidden shim_copy_fault
.type shim_copy_fault, %function
shim_copy_fault:
    ret
.size shim_copy_fault, .-shim_copy_fault

// Probe a complete A64 instruction, including an EOF/SIGBUS check. No snapshot
// allocation is needed just to decide whether a deferred edge became readable.
.p2align 4
.global shim_source_probe
.hidden shim_source_probe
.type shim_source_probe, %function
shim_source_probe:
    hint #34
.global shim_source_probe4
.hidden shim_source_probe4
shim_source_probe4:
    ldr w3, [x0]
    mov w0, #0
    ret
.size shim_source_probe, .-shim_source_probe

.global shim_source_unreadable
.hidden shim_source_unreadable
.type shim_source_unreadable, %function
shim_source_unreadable:
    mov w0, #-1
    ret
.size shim_source_unreadable, .-shim_source_unreadable

// C ABI: x0 = actual 4-byte-aligned guest source, x1 = host *mut u32 destination.
// Single-copy atomic Acquire load; return 0 on success or the fault address from siginfo.
.p2align 4
.global shim_source_load_u32_acquire
.hidden shim_source_load_u32_acquire
.type shim_source_load_u32_acquire, %function
shim_source_load_u32_acquire:
    hint #34
.global shim_source_load_u32_acquire4
.hidden shim_source_load_u32_acquire4
shim_source_load_u32_acquire4:
    ldar w3, [x0]
    str w3, [x1]
    mov w0, #0
    ret
.size shim_source_load_u32_acquire, .-shim_source_load_u32_acquire

// C ABI: x0 = host address to pre-probe for write permission without losing concurrent stores.
// Uses ldxrb/stxrb so concurrent writers never observe a stale byte writeback.
// Return 0 on success or the faulting host address from siginfo on SEGV/BUS.
.p2align 4
.global shim_probe_write_u8
.hidden shim_probe_write_u8
.type shim_probe_write_u8, %function
shim_probe_write_u8:
    hint #34
.global shim_probe_write_u8_guarded
.hidden shim_probe_write_u8_guarded
shim_probe_write_u8_guarded:
1:
    ldxrb w1, [x0]
    stxrb w2, w1, [x0]
.global shim_probe_write_u8_guarded_end
.hidden shim_probe_write_u8_guarded_end
shim_probe_write_u8_guarded_end:
    cbnz w2, 1b
    mov w0, #0
    ret
.size shim_probe_write_u8, .-shim_probe_write_u8

// C ABI: x0 = writable host VA for DC CIVAC (guarded against SEGV/BUS).
// Returns 0 on success or the faulting host address from siginfo.
.p2align 4
.global shim_dc_civac
.hidden shim_dc_civac
.type shim_dc_civac, %function
shim_dc_civac:
    hint #34
.global shim_dc_civac_insn
.hidden shim_dc_civac_insn
shim_dc_civac_insn:
    dc civac, x0
    mov w0, #0
    ret
.size shim_dc_civac, .-shim_dc_civac
