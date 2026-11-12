.text
.global _start
.type _start,@function
_start:
    mov value(%rip), %rax
    test %rax, %rax
    jne .Lbss_failed
    mov $1, %eax
    mov $1, %edi
    lea message(%rip), %rsi
    mov $message_end-message, %edx
    syscall
    cmp $message_end-message, %rax
    jne .Lwrite_failed
    mov $60, %eax
    mov $38, %edi
    syscall
.Lbss_failed:
    mov $60, %eax
    mov $3, %edi
    syscall
.Lwrite_failed:
    mov $60, %eax
    mov $2, %edi
    syscall
.size _start, .-_start

.section .rodata
message:
    .ascii "xta64 bss write: ok\n"
message_end:

.bss
.align 8
.lcomm value, 8

.section .note.GNU-stack,"",@progbits
