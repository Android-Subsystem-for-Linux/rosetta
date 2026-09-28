// 探测客体 x18 写入穿过 Gum 代码块与 syscall 接缝的行为。
.text
.global _start
.type _start, %function
_start:
    mov x18, #0x1234
    b 1f
1:
    mov x16, #0x1234
    cmp x18, x16
    b.ne 2f
    mov x0, #0
    b 3f
2:
    mov x0, #1
3:
    mov x8, #93
    svc #0
