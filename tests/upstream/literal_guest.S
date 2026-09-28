// 验证向后读取的整数与向量 PC 相对字面量，以及符号扩展。
.text
.align 4
literal_x:
    .quad 0x123456789abcdef0
literal_word:
    .word -1
.align 4
literal_q:
    .quad 3, 4
.global _start
.type _start, %function
_start:
    ldr x12, literal_x
    movz x14, #0xdef0
    movk x14, #0x9abc, lsl #16
    movk x14, #0x5678, lsl #32
    movk x14, #0x1234, lsl #48
    cmp x12, x14
    b.ne 2f
    ldrsw x13, literal_word
    mov x14, #-1
    cmp x13, x14
    b.ne 2f
    ldr q4, literal_q
    umov x13, v4.d[0]
    cmp x13, #3
    b.ne 2f
    umov x13, v4.d[1]
    cmp x13, #4
    b.ne 2f
    mov x0, #0
    b 3f
2:
    mov x0, #1
3:
    mov x8, #93
    svc #0
