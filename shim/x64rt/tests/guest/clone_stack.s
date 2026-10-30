.text
.global _start
.type _start,@function
_start:
    call test_clone
    test %rax, %rax
    jne .Lfailed
    call test_clone3
    test %rax, %rax
    jz .Lclone3_passed
    add $93, %eax
    mov %rax, %rdi
    mov $60, %eax
    syscall
.Lclone3_passed:
    mov $60, %eax
    mov $42, %edi
    syscall
.Lfailed:
    mov $60, %eax
    mov $90, %edi
    syscall

.type test_clone,@function
test_clone:
    mov $9, %eax
    xor %edi, %edi
    mov $0x10000, %esi
    mov $3, %edx
    mov $0x22, %r10d
    mov $-1, %r8
    xor %r9d, %r9d
    syscall
    test %rax, %rax
    js .Lclone_parent_failed
    lea 0x10000(%rax), %r12
    mov $56, %eax
    mov $0x20011, %edi
    mov %r12, %rsi
    xor %edx, %edx
    xor %r10d, %r10d
    xor %r8d, %r8d
    xor %r9d, %r9d
    syscall
    test %rax, %rax
    jz .Lclone_child
    js .Lclone_parent_failed
    mov %rax, %r13
    sub $16, %rsp
    movq $0, (%rsp)
    mov $61, %eax
    mov %r13, %rdi
    mov %rsp, %rsi
    xor %edx, %edx
    xor %r10d, %r10d
    syscall
    cmp %r13, %rax
    jne .Lclone_wait_failed
    cmpl $0, (%rsp)
    jne .Lclone_wait_failed
    add $16, %rsp
    xor %eax, %eax
    ret
.Lclone_wait_failed:
    add $16, %rsp
.Lclone_parent_failed:
    mov $1, %eax
    ret
.Lclone_child:
    cmp %r12, %rsp
    jne .Lclone_child_failed
    sub $16, %rsp
    movabs $0x6b636174735f6469, %rax
    mov %rax, (%rsp)
    cmp %rax, (%rsp)
    jne .Lclone_child_failed
    mov $1, %eax
    mov $1, %edi
    lea clone_message(%rip), %rsi
    mov $clone_message_end-clone_message, %edx
    syscall
    cmp $clone_message_end-clone_message, %rax
    jne .Lclone_child_failed
    mov $60, %eax
    xor %edi, %edi
    syscall
.Lclone_child_failed:
    mov $60, %eax
    mov $91, %edi
    syscall

.type test_clone3,@function
test_clone3:
    mov $9, %eax
    xor %edi, %edi
    mov $0x10000, %esi
    mov $3, %edx
    mov $0x22, %r10d
    mov $-1, %r8
    xor %r9d, %r9d
    syscall
    test %rax, %rax
    js .Lclone_parent_failed
    mov %rax, %r13
    lea 0x10000(%rax), %r12
    sub $88, %rsp
    mov %rsp, %rdi
    xor %eax, %eax
    mov $11, %ecx
    rep stosq
    movq $0xa0000, (%rsp)
    movq $17, 32(%rsp)
    mov %r13, 40(%rsp)
    movq $0x10000, 48(%rsp)
    mov %r13, 56(%rsp)
    mov $435, %eax
    mov %rsp, %rdi
    mov $88, %esi
    syscall
    test %rax, %rax
    jz .Lclone3_child
    add $88, %rsp
    test %rax, %rax
    js .Lclone3_parent_failed
    mov %rax, %r13
    sub $16, %rsp
    movq $0, (%rsp)
    mov $61, %eax
    mov %r13, %rdi
    mov %rsp, %rsi
    xor %edx, %edx
    xor %r10d, %r10d
    syscall
    cmp %r13, %rax
    jne .Lclone3_wait_failed
    cmpl $0, (%rsp)
    jne .Lclone3_wait_failed
    add $16, %rsp
    xor %eax, %eax
    ret
.Lclone3_wait_failed:
    add $16, %rsp
    mov $2, %eax
    ret
.Lclone3_parent_failed:
    neg %rax
    ret
.Lclone3_child:
    cmp %r12, %rsp
    jne .Lclone_child_failed
    sub $16, %rsp
    mov $158, %eax
    mov $0x1003, %edi
    mov %rsp, %rsi
    syscall
    test %rax, %rax
    jne .Lclone_child_failed
    cmp %r13, (%rsp)
    jne .Lclone_child_failed
    movabs $0x6b636174735f6469, %rax
    mov %rax, (%rsp)
    cmp %rax, (%rsp)
    jne .Lclone_child_failed
    mov $1, %eax
    mov $1, %edi
    lea clone3_message(%rip), %rsi
    mov $clone3_message_end-clone3_message, %edx
    syscall
    cmp $clone3_message_end-clone3_message, %rax
    jne .Lclone_child_failed
    mov $60, %eax
    xor %edi, %edi
    syscall

.section .rodata
clone_message:
    .ascii "x64rt clone stack: ok\n"
clone_message_end:
clone3_message:
    .ascii "x64rt clone3 stack: ok\n"
clone3_message_end:

.section .note.GNU-stack,"",@progbits
