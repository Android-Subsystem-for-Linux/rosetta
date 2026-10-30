.text
.global _start
.type _start,@function
_start:
    mov $12, %eax
    xor %edi, %edi
    syscall
    mov %rax, %r12
    lea _end(%rip), %rbx
    add $4095, %rbx
    and $-4096, %rbx
    cmp %rbx, %r12
    jne .Linitial_failed

    lea 0x2000(%r12), %rdi
    mov $9, %eax
    mov $0x1000, %esi
    mov $3, %edx
    mov $0x100022, %r10d
    mov $-1, %r8
    xor %r9d, %r9d
    syscall
    lea 0x2000(%r12), %rbx
    cmp %rbx, %rax
    jne .Lreserve_failed

    lea 0x4000(%r12), %rdi
    mov %rdi, %r13
    mov $12, %eax
    syscall
    cmp %r12, %rax
    jne .Lcollision_failed

    mov $11, %eax
    mov %rbx, %rdi
    mov $0x1000, %esi
    syscall
    test %rax, %rax
    jne .Lunreserve_failed

    mov $12, %eax
    mov %r13, %rdi
    syscall
    cmp %r13, %rax
    jne .Lgrow_failed
    mov $0x123456789abcdef0, %rbx
    mov %rbx, 0x3000(%r12)
    cmp %rbx, 0x3000(%r12)
    jne .Lwrite_failed

    lea 0x1000(%r12), %rdi
    mov $12, %eax
    syscall
    lea 0x1000(%r12), %rbx
    cmp %rbx, %rax
    jne .Lshrink_failed

    mov $12, %eax
    mov %r13, %rdi
    syscall
    cmp %r13, %rax
    jne .Lregrow_failed
    cmpq $0, 0x3000(%r12)
    jne .Lzero_failed

    lea -1(%r12), %rdi
    mov $12, %eax
    syscall
    cmp %r13, %rax
    jne .Linvalid_failed

    mov $1, %eax
    mov $1, %edi
    lea message(%rip), %rsi
    mov $message_end-message, %edx
    syscall
    cmp $message_end-message, %rax
    jne .Lwrite_failed
    mov $60, %eax
    mov $39, %edi
    syscall
.Linitial_failed:
    mov $1, %edi
    jmp .Lfail
.Lreserve_failed:
    mov $2, %edi
    jmp .Lfail
.Lcollision_failed:
    mov $3, %edi
    jmp .Lfail
.Lunreserve_failed:
    mov $4, %edi
    jmp .Lfail
.Lgrow_failed:
    mov $5, %edi
    jmp .Lfail
.Lshrink_failed:
    mov $6, %edi
    jmp .Lfail
.Lregrow_failed:
    mov $7, %edi
    jmp .Lfail
.Lzero_failed:
    mov $8, %edi
    jmp .Lfail
.Linvalid_failed:
    mov $9, %edi
    jmp .Lfail
.Lwrite_failed:
    mov $10, %edi
.Lfail:
    mov $60, %eax
    syscall
.size _start, .-_start

.section .rodata
message:
    .ascii "x64rt brk: ok\n"
message_end:

.section .note.GNU-stack,"",@progbits
