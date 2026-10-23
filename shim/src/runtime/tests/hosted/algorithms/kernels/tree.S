    .p2align 4
    .global shim_bench_tree
    .type shim_bench_tree,%function
shim_bench_tree:
    stp x29, x30, [sp, #-64]!
    stp x19, x20, [sp, #16]
    stp x21, x22, [sp, #32]
    mov x29, sp
    mov x19, x0
    mov x20, x1
    mov x21, x2
    mov x22, xzr
1:
    mov x0, x19
    mov x1, x20
    mov x2, xzr
    bl 2f
    add x22, x22, x0
    subs x21, x21, #1
    b.ne 1b
    mov x0, x22
    ldp x19, x20, [sp, #16]
    ldp x21, x22, [sp, #32]
    ldp x29, x30, [sp], #64
    ret
2:
    // a64bench::traverse 的完整140字节；直接BL相对位置不变。
    .inst 0xa9bc7bfd,0xa9015ff8,0xa90257f6,0xa9034ff4,0x910003fd,0xeb01005f,0x540002c2
    .inst 0xaa0203f4,0xaa0103f3,0xaa0003f5,0xaa1f03f6,0x52800317,0x9b175688,0xaa1503e0
    .inst 0xaa1303e1,0xa9400918,0xf9400914,0x97ffffef,0x8b160308,0xeb13029f,0x8b000116
    .inst 0x54fffee3,0xaa1603e0,0xa9434ff4,0xa94257f6,0xa9415ff8,0xa8c47bfd,0xd65f03c0
    .inst 0xaa1f03f6,0xaa1603e0,0xa9434ff4,0xa94257f6,0xa9415ff8,0xa8c47bfd,0xd65f03c0
    .global shim_bench_tree_end
shim_bench_tree_end:
    .size shim_bench_tree, .-shim_bench_tree
