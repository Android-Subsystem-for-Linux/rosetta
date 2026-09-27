// 无 libc 的 ARM64 客体：条件分支与计算夹在独占读写之间。
.text
.global _start
.type _start, %function
_start:
    adrp x13, counter
    add x13, x13, :lo12:counter
    mov x14, #0
    mov x15, #1000
1:
    ldaxr x12, [x13]
    cmp x12, x14
    b.ne 2f
    add x12, x12, #1
    stxr w11, x12, [x13]
    cbnz w11, 1b
    add x14, x14, #1
    subs x15, x15, #1
    b.ne 1b
    ldr x12, [x13]
    cmp x12, #1000
    b.ne 2f
    mov x0, #0
    b 3f
2:
    mov x0, #1
3:
    mov x8, #93
    svc #0

.bss
.align 3
counter:
    .skip 8
