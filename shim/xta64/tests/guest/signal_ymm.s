.text
.global _start
.type _start,@function
_start:
    mov $13, %eax
    mov $10, %edi
    lea action(%rip), %rsi
    xor %edx, %edx
    mov $8, %r10d
    syscall
    test %rax, %rax
    jne .Laction_failed

    lea vector(%rip), %rsi
    vmovdqu (%rsi), %ymm0
    mov $39, %eax
    syscall
    test %rax, %rax
    jle .Lpid_failed
    mov %rax, %r12
    mov $186, %eax
    syscall
    test %rax, %rax
    jle .Ltid_failed
    mov %rax, %rsi
    mov $234, %eax
    mov %r12, %rdi
    mov $10, %edx
    syscall
    test %rax, %rax
    jne .Lkill_failed

    lea actual(%rip), %rsi
    vmovdqu %ymm0, (%rsi)
    lea vector(%rip), %rsi
    lea actual(%rip), %rdi
    mov $32, %ecx
    repe cmpsb
    jne .Lstate_failed

    mov $1, %eax
    mov $1, %edi
    lea message(%rip), %rsi
    mov $message_end-message, %edx
    syscall
    cmp $message_end-message, %rax
    jne .Lwrite_failed
    mov $60, %eax
    mov $40, %edi
    syscall

.Lpid_failed:
    neg %rax
    mov %rax, %rdi
    jmp .Lfail
.Ltid_failed:
    neg %rax
    mov %rax, %rdi
    jmp .Lfail
.Laction_failed:
    mov $1, %edi
    jmp .Lfail
.Lkill_failed:
    neg %rax
    mov %rax, %rdi
    jmp .Lfail
.Lstate_failed:
    mov $3, %edi
    jmp .Lfail
.Lwrite_failed:
    mov $4, %edi
.Lfail:
    mov $60, %eax
    syscall
.size _start, .-_start

.type handler,@function
handler:
    vpxor %ymm0, %ymm0, %ymm0
    ret

.type restorer,@function
restorer:
    mov $15, %eax
    syscall

.section .rodata
message:
    .ascii "xta64 signal ymm: ok\n"
message_end:
vector:
    .byte 0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77
    .byte 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff
    .byte 0x10, 0x21, 0x32, 0x43, 0x54, 0x65, 0x76, 0x87
    .byte 0x98, 0xa9, 0xba, 0xcb, 0xdc, 0xed, 0xfe, 0x0f

.data
.align 16
action:
    .quad handler
    .quad 0x04000004
    .quad restorer
    .quad 0

.bss
.align 32
actual:
    .zero 32

.section .note.GNU-stack,"",@progbits
