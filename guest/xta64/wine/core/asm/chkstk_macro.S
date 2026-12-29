// Windows ARM64/ARM64EC freestanding stack probe (`__chkstk`) and `-C panic=abort` unwind stub bodies.
.macro emit_chkstk_body
    lsl  x16, x15, #4
    sub  x16, sp, x16
    and  x16, x16, #-4096
    mov  x17, sp
    and  x17, x17, #-4096
1:
    cmp  x17, x16
    b.ls 2f
    sub  x17, x17, #0x1000
    ldr  wzr, [x17]
    b    1b
2:
    ret
.endm

// `core` / `compiler_builtins` 预编译 `.xdata` 引用；`-C panic=abort` 下永不展开，
// 返回 `ExceptionContinueSearch (1)` 允许 Windows SEH 展开器继续向调用方查找处理器。
.macro emit_cxx_frame_handler3_body
    mov  w0, #1
    ret
.endm
