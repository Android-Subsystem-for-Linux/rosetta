
    .text

    .p2align 4
    .global shim_bench_call_stack
    .type shim_bench_call_stack,%function
shim_bench_call_stack:
    stp x19, x20, [sp, #-32]!
    stp x29, x30, [sp, #16]
    mov x19, sp
    mov x20, x0
    mov x0, x1
    mov x1, x2
    mov x2, x3
    mov sp, x4
    blr x20
    mov sp, x19
    ldp x29, x30, [sp, #16]
    ldp x19, x20, [sp], #32
    ret
    .size shim_bench_call_stack, .-shim_bench_call_stack

    .macro shim_algorithm_driver target
        stp x29, x30, [sp, #-64]!
        stp x19, x20, [sp, #16]
        stp x21, x22, [sp, #32]
        mov x29, sp
        mov x19, x0
        mov x20, x1
        mov x21, x2
        mov x22, xzr
    9:
        mov x0, x19
        mov x1, x20
        bl \target
        add x22, x22, x0
        subs x21, x21, #1
        b.ne 9b
        mov x0, x22
        ldp x19, x20, [sp, #16]
        ldp x21, x22, [sp, #32]
        ldp x29, x30, [sp], #64
        ret
    .endm
    .p2align 4
    .global shim_bench_empty
    .type shim_bench_empty,%function
shim_bench_empty:
    mov x0, #0
    ret
    .global shim_bench_empty_end
shim_bench_empty_end:
    .size shim_bench_empty, .-shim_bench_empty

    .p2align 4
    .global shim_bench_walk
    .type shim_bench_walk,%function
shim_bench_walk:
    shim_algorithm_driver 7f
7:
    mov x3, xzr
    mov x4, xzr
    mov x5, x1
    mov x7, #24
3:
    madd x6, x3, x7, x0
    ldp x8, x3, [x6]
    add x4, x4, x8
    subs x5, x5, #1
    b.ne 3b
    mov x0, x4
    ret
    .global shim_bench_walk_end
shim_bench_walk_end:
    .size shim_bench_walk, .-shim_bench_walk

    .p2align 4
    .global shim_bench_quad
    .type shim_bench_quad,%function
shim_bench_quad:
    shim_algorithm_driver 8f
8:
    mov x3, #0
    mov x4, #1
    mov x5, #2
    mov x6, #3
    mov x7, #24
    mov x10, xzr
    mov x12, x1
6:
    madd x8, x3, x7, x0
    ldp x9, x3, [x8]
    add x10, x10, x9
    madd x8, x4, x7, x0
    ldp x9, x4, [x8]
    add x10, x10, x9
    madd x8, x5, x7, x0
    ldp x9, x5, [x8]
    add x10, x10, x9
    madd x8, x6, x7, x0
    ldp x9, x6, [x8]
    add x10, x10, x9
    subs x12, x12, #1
    b.ne 6b
    mov x0, x10
    ret
    .global shim_bench_quad_end
shim_bench_quad_end:
    .size shim_bench_quad, .-shim_bench_quad

    .p2align 4
    .global shim_bench_scan
    .type shim_bench_scan,%function
shim_bench_scan:
    shim_algorithm_driver 4f
4:
    mov x3, xzr
    mov x5, x0
    mov x6, x1
5:
    ldr x7, [x5], #24
    add x3, x3, x7
    subs x6, x6, #1
    b.ne 5b
    mov x0, x3
    ret
    .global shim_bench_scan_end
shim_bench_scan_end:
    .size shim_bench_scan, .-shim_bench_scan
    .p2align 4
    .global shim_bench_stride
    .type shim_bench_stride,%function
shim_bench_stride:
    shim_algorithm_driver 10f
10:
    mov x3, xzr
    mov x4, #24
    mov x5, x0
    mov x6, x1
11:
    ldr x7, [x5]
    add x5, x5, x4
    add x3, x3, x7
    subs x6, x6, #1
    b.ne 11b
    mov x0, x3
    ret
    .global shim_bench_stride_end
shim_bench_stride_end:
    .size shim_bench_stride, .-shim_bench_stride
