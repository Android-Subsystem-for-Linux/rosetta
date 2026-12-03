// x86 自修改与交叉修改代码：跨产物改写、同一产物内改写后续指令、
// 写入密集期结束后的再次写保护，以及经 read(2) 由内核写入代码页。
// 退出码 0 表示全部通过；其它值标识失败的检查。
.text
.global _start
.type _start,@function
_start:
    // r12 = RWX 页
    mov $9, %eax
    xor %edi, %edi
    mov $4096, %esi
    mov $7, %edx
    mov $0x22, %r10d
    mov $-1, %r8
    xor %r9d, %r9d
    syscall
    test %rax, %rax
    js .Lfail_mmap
    mov %rax, %r12

    // mov eax, 1; ret
    movb $0xb8, 0(%r12)
    movl $1, 1(%r12)
    movb $0xc3, 5(%r12)
    call *%r12
    cmp $1, %eax
    jne .Lfail_first

    // 已编译并受监视的产物被另一产物改写立即数。
    movl $2, 1(%r12)
    call *%r12
    cmp $2, %eax
    jne .Lfail_cross

    // 同一产物：store 改写紧随其后的 mov 立即数，x86 要求下一条即看到。
    //   +0x100: mov %al, 1(%rip)      88 05 01 00 00 00
    //   +0x106: mov $imm32, %ecx      b9 xx xx xx xx   (立即数在 +0x107)
    //   +0x10b: mov %ecx, %eax        89 c8
    //   +0x10d: ret                   c3
    lea 0x100(%r12), %r13
    movl $0x00010588, 0(%r13)
    movw $0x0000, 4(%r13)
    movb $0xb9, 6(%r13)
    movl $0, 7(%r13)
    movw $0xc889, 11(%r13)
    movb $0xc3, 13(%r13)
    // 足够多轮使写入密集期多次冷却：每轮都必须看到本轮写入的低字节。
    mov $1, %ebx
.Lself_loop:
    mov %ebx, %eax
    call *%r13
    cmp %bl, %al
    jne .Lfail_self
    inc %ebx
    cmp $600, %ebx
    jne .Lself_loop

    // 内核经 read(2) 写入代码页：不经过本进程的写保护，由入场核对发现。
    mov $22, %eax           // pipe
    lea pipefd(%rip), %rdi
    syscall
    test %rax, %rax
    jnz .Lfail_pipe
    mov $1, %eax            // write(pipefd[1], &value, 4)
    mov pipefd+4(%rip), %edi
    lea value(%rip), %rsi
    mov $4, %edx
    syscall
    cmp $4, %rax
    jne .Lfail_pipe
    xor %eax, %eax          // read(pipefd[0], r12+1, 4)
    mov pipefd(%rip), %edi
    lea 1(%r12), %rsi
    mov $4, %edx
    syscall
    cmp $4, %rax
    jne .Lfail_pipe
    call *%r12
    cmp value(%rip), %eax
    jne .Lfail_kernel

    mov $1, %eax
    mov $1, %edi
    lea message(%rip), %rsi
    mov $message_end-message, %edx
    syscall
    mov $60, %eax
    xor %edi, %edi
    syscall
.Lfail_mmap:
    mov $10, %edi
    jmp .Lexit
.Lfail_first:
    mov $11, %edi
    jmp .Lexit
.Lfail_cross:
    mov $12, %edi
    jmp .Lexit
.Lfail_self:
    mov $13, %edi
    jmp .Lexit
.Lfail_pipe:
    mov $14, %edi
    jmp .Lexit
.Lfail_kernel:
    mov $15, %edi
.Lexit:
    mov $60, %eax
    syscall
.size _start, .-_start

.data
pipefd:
    .long 0, 0
value:
    .long 0x12345678

.section .rodata
message:
    .ascii "x64 smc: ok\n"
message_end:

.section .note.GNU-stack,"",@progbits
