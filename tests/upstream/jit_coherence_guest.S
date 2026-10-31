// JIT 式代码改写：每轮在 RWX 页重写函数，按 CTR_EL0 行宽逐行 DC CVAU、DSB、
// 逐行 IC IVAU、DSB、ISB 后执行，必须得到本轮写入的结果。小函数跨 5 行，
// 大函数跨约 26 行，超过运行时一次暂存的 IC 行数。退出码 0 表示全部通过。
.text
.global _start
.type _start, %function
_start:
    mov x0, #0
    mov x1, #0x10000
    mov x2, #7
    mov x3, #0x22
    mov x4, #-1
    mov x5, #0
    mov x8, #222
    svc #0
    cmn x0, #4095
    b.hs .Lfail_mmap
    mov x19, x0
    add x22, x19, #4096
    mov w20, #1
.Lround:
    mov x0, x19
    mov w1, w20
    mov w2, #78
    bl emit
    mov x1, x0
    mov x0, x19
    bl clear_cache
    blr x19
    add w21, w20, #78
    cmp w0, w21
    b.ne .Lfail_small

    mov x0, x22
    mov w1, w20
    mov w2, #400
    bl emit
    mov x1, x0
    mov x0, x22
    bl clear_cache
    blr x22
    add w21, w20, #400
    cmp w0, w21
    b.ne .Lfail_large

    add w20, w20, #1
    cmp w20, #300
    b.ne .Lround
    mov x0, #0
    b .Lexit
.Lfail_mmap:
    mov x0, #10
    b .Lexit
.Lfail_small:
    mov x0, #11
    b .Lexit
.Lfail_large:
    mov x0, #12
.Lexit:
    mov x8, #93
    svc #0
.size _start, .-_start

// x0=目标，w1=初值，w2=ADD 条数：写入 MOVZ w0,#初值；ADD w0,w0,#1 × w2；RET。
// 返回 x0 = 写入末尾。
.type emit, %function
emit:
    and w4, w1, #0xffff
    lsl w4, w4, #5
    movz w3, #0x5280, lsl #16
    orr w3, w3, w4
    str w3, [x0], #4
    movz w3, #0x0400
    movk w3, #0x1100, lsl #16
1:
    cbz w2, 2f
    str w3, [x0], #4
    sub w2, w2, #1
    b 1b
2:
    movz w3, #0x03c0
    movk w3, #0xd65f, lsl #16
    str w3, [x0], #4
    ret
.size emit, .-emit

// [x0, x1)：与 libgcc __clear_cache 相同的顺序。
.type clear_cache, %function
clear_cache:
    mrs x2, ctr_el0
    ubfx x3, x2, #16, #4
    mov x4, #4
    lsl x4, x4, x3
    sub x6, x4, #1
    bic x5, x0, x6
1:
    dc cvau, x5
    add x5, x5, x4
    cmp x5, x1
    b.lo 1b
    dsb ish
    and x3, x2, #0xf
    mov x4, #4
    lsl x4, x4, x3
    sub x6, x4, #1
    bic x5, x0, x6
2:
    ic ivau, x5
    add x5, x5, x4
    cmp x5, x1
    b.lo 2b
    dsb ish
    isb
    ret
.size clear_cache, .-clear_cache
