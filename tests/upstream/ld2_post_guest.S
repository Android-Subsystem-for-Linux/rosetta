// 验证向量结构访存的立即数后索引、双寄存器解交错和逻辑基址写回。
.text
.global _start
.type _start, %function
_start:
    adrp x1, data
    add x1, x1, :lo12:data
    mov x2, x1
    ld2 {v4.2d, v5.2d}, [x1], #32
    add x2, x2, #32
    cmp x1, x2
    b.ne 2f
    umov x3, v4.d[0]
    cmp x3, #1
    b.ne 2f
    umov x3, v5.d[0]
    cmp x3, #2
    b.ne 2f
    umov x3, v4.d[1]
    cmp x3, #3
    b.ne 2f
    umov x3, v5.d[1]
    cmp x3, #4
    b.ne 2f
    mov x0, #0
    b 3f
2:
    mov x0, #1
3:
    mov x8, #93
    svc #0

.data
.align 4
data:
    .quad 1, 2, 3, 4
