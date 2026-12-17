// 验证 JIT 缓存维护指令使用客体逻辑地址，并能在 employee 中执行。
.text
.global _start
.type _start, %function
_start:
    adrp x0, _start
    add x0, x0, :lo12:_start
    dc cvau, x0
    dsb ish
    ic ivau, x0
    dsb ish
    isb
    mov x0, #0
    mov x8, #93
    svc #0
