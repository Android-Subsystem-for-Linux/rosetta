// Windows ARM64 freestanding stack probe: x15 = allocation size >> 4 (16-byte units).
.text
.balign 16
.globl __chkstk
__chkstk:
    lsl x16, x15, #4
    mov x17, sp
1:
    sub x17, x17, #0x1000
    ldr wzr, [x17]
    subs x16, x16, #0x1000
    b.hi 1b
    ret
