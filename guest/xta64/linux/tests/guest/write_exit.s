.text
.global _start
.type _start,@function
_start:
    mov $1, %eax
    mov $1, %edi
    lea message(%rip), %rsi
    mov $message_end-message, %edx
    syscall
    cmp $message_end-message, %rax
    jne .Lwrite_failed
    mov $60, %eax
    mov $37, %edi
    syscall
.Lwrite_failed:
    mov $60, %eax
    mov $2, %edi
    syscall
.size _start, .-_start

.section .rodata
message:
    .ascii "xta64 static write: ok\n"
message_end:

.section .note.GNU-stack,"",@progbits
