// 无 libc 的 ARM64 客体：反复执行跨缓存块的独占加一循环。
// 若地址转换持续破坏硬件预约，本程序会一直留在重试分支。
.text
.global _start
.type _start, %function
_start:
    adrp x13, counter
    add x13, x13, :lo12:counter
    mov x15, #1000
1:
    ldxr x12, [x13]
    add x12, x12, #1
    stxr w14, x12, [x13]
    cbnz w14, 1b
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
