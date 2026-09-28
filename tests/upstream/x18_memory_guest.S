// 客体写 x18 后通过 mmap 与首次访存，探测宿主故障交接。
.text
.global _start
.type _start, %function
_start:
    mov x18, #0x1234
    mov x0, #0
    mov x1, #4096
    mov x2, #3
    mov x3, #0x22
    mov x4, #-1
    mov x5, #0
    mov x8, #222
    svc #0
    cmp x0, #0
    b.lt 2f
    str x18, [x0]
    ldr x9, [x0]
    cmp x9, x18
    b.ne 2f
    mov x0, #0
    b 3f
2:
    mov x0, #1
3:
    mov x8, #93
    svc #0
