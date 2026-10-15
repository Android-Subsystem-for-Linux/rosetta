.text
.macro push_return pad
mov x17, #0x1234
ldr w16, [x28, #4096]
add w16, w16, #32
str w16, [x28, #4096]
add x16, x28, x16
sub x16, x16, #32
adr x30, \pad
stp x17, x30, [x16, #16]
mov x30, sp
str x30, [x16]
.endm
.macro pop_return
ldr w16, [x28, #4096]
cbz w16, ret_bad
sub w16, w16, #32
str w16, [x28, #4096]
add x16, x28, x16
ldr x17, [x16]
sub x17, sp, x17
cbnz x17, ret_bad
ldp x16, x17, [x16, #16]
eor x16, x16, x30
cbnz x16, ret_bad
ret x17
.endm
.p2align 6
.global returns_loop
.type returns_loop,%function
returns_loop:
stp x19, x20, [sp, #-64]!
stp x21, x22, [sp, #16]
stp x27, x28, [sp, #32]
stp x29, x30, [sp, #48]
mov x28, x0
mov x19, x1
mov x20, x2
mov x21, x3
mov x0, #0
mov x27, #0xa0000000
msr nzcv, x27
cbnz x21, 3f
1: mov x1, x20
bl recursive_native
sub x19, x19, #1
cbnz x19, 1b
b 5f
3: mov x1, x20
push_return 4f
bl 6f
4: sub x19, x19, #1
cbnz x19, 3b
b 5f
6: mov x30, #0x1234
b recursive_shadow
5: mrs x16, nzcv
eor x16, x16, x27
cbnz x16, ret_bad
ldp x29, x30, [sp, #48]
ldp x27, x28, [sp, #32]
ldp x21, x22, [sp, #16]
ldp x19, x20, [sp], #64
ret
.p2align 6
recursive_native:
stp x1, x30, [sp, #-16]!
add x0, x0, #1
cbz x1, 1f
sub x1, x1, #1
bl recursive_native
1: ldp x1, x30, [sp], #16
ret
.p2align 6
recursive_shadow:
stp x1, x30, [sp, #-16]!
add x0, x0, #1
cbz x1, 1f
sub x1, x1, #1
push_return 2f
bl 3f
2:
1: ldp x1, x30, [sp], #16
pop_return
3: mov x30, #0x1234
b recursive_shadow
ret_bad: brk #2
.section .note.GNU-stack,"",%progbits
