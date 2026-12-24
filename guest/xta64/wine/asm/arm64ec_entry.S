// ARM64EC raw entry stubs (placeholder for Commit 1 toolchain verification; full implementation in Commit 3).
.text
.balign 16
.globl ExitToX64
ExitToX64:
    brk #1

.balign 16
.globl DispatchJump
DispatchJump:
    brk #1

.balign 16
.globl RetToEntryThunk
RetToEntryThunk:
    brk #1
