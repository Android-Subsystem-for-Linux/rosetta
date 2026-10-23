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
    b.lo 2f
.global shim_source_load16
.hidden shim_source_load16
shim_source_load16:
    ldr q0, [x0]
    ldr q1, [x1]
    cmeq v0.16b, v0.16b, v1.16b
    uminv b0, v0.16b
    umov w3, v0.b[0]
    cmp w3, #255
    b.ne 5f
    add x0, x0, #16
    add x1, x1, #16
    sub x2, x2, #16
    cmp x2, #16
    b.hs shim_source_load16
2:
    cmp x2, #4
    b.lo 3f
.global shim_source_load4
.hidden shim_source_load4
shim_source_load4:
    ldr w3, [x0]
    ldr w4, [x1]
    cmp w3, w4
    b.ne 5f
    add x0, x0, #4
    add x1, x1, #4
    sub x2, x2, #4
    cmp x2, #4
    b.hs shim_source_load4
3:
    cbz x2, 4f
.global shim_source_load1
.hidden shim_source_load1
shim_source_load1:
    ldrb w3, [x0]
    ldrb w4, [x1]
    cmp w3, w4
    b.ne 5f
    add x0, x0, #1
    add x1, x1, #1
    subs x2, x2, #1
    b.ne shim_source_load1
4:
    mov w0, #0
    ret
5:
    mov w0, #1
    ret
.size shim_source_compare, .-shim_source_compare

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
