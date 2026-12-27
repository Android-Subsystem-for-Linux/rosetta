// Windows ARM64 freestanding stack probe (`__chkstk`) and `-C panic=abort` unwind stub.
.text
.balign 16
.globl __chkstk
__chkstk:
    emit_chkstk_body

.balign 16
.globl __CxxFrameHandler3
__CxxFrameHandler3:
    emit_cxx_frame_handler3_body
