// 专用 OCI 生命周期输入，不属于上游 baseline。
// s: 零 syscall 循环；f: clone/wait4；其他参数打印并正常退出。
.text
.global _start
.type _start, %function
_start:
    ldr x0, [sp]
    cmp x0, #2
    b.lt print
    ldr x1, [sp, #16]
    ldrb w2, [x1]
    cmp w2, #'s'
    b.eq spin
    cmp w2, #'f'
    b.eq fork_probe
print:
    mov x0, #1
    adr x1, message
    mov x2, #message_end-message
    mov x8, #64
    svc #0
    mov x0, #0
    mov x8, #93
    svc #0
    brk #0
spin:
    b spin
fork_probe:
    mov x0, #17
    mov x1, #0
    mov x2, #0
    mov x3, #0
    mov x4, #0
    mov x8, #220
    svc #0
    tbnz x0, #63, fail
    cbz x0, child
    mov x19, x0
    sub sp, sp, #16
    mov x1, sp
    mov x2, #0
    mov x3, #0
    mov x8, #260
    svc #0
    cmp x0, x19
    b.ne fail
    ldr w0, [sp]
    cbnz w0, fail
    add sp, sp, #16
    b print
child:
    mov x0, #0
    mov x8, #93
    svc #0
    brk #0
fail:
    mov x0, #1
    mov x8, #93
    svc #0
    brk #0
message:
    .ascii "DBT_LIFECYCLE_EXEC\n"
message_end:
