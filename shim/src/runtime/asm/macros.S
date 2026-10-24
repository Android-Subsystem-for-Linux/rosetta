
.text
// 两个入口按目标特性展开同一保存序列，普通路径不增加模式分支。
.macro shim_save_host
sub sp, sp, #272
stp x19, x20, [sp, #0]
stp x21, x22, [sp, #16]
stp x23, x24, [sp, #32]
stp x25, x26, [sp, #48]
stp x27, x28, [sp, #64]
stp x29, x30, [sp, #80]
str x18, [sp, #96]
mrs x16, nzcv
str x16, [sp, #104]
mrs x16, fpsr
str x16, [sp, #112]
mrs x16, fpcr
str x16, [sp, #120]
stp q8, q9, [sp, #128]
stp q10, q11, [sp, #160]
stp q12, q13, [sp, #192]
stp q14, q15, [sp, #224]
.endm
// 不通过 BL 共享保存代码；x30 仍是 guest 状态，源码只有一个所有者。
.macro shim_save_guest
str x0, [x28, #0]
str x1, [x28, #8]
str x2, [x28, #16]
str x3, [x28, #24]
str x4, [x28, #32]
str x5, [x28, #40]
str x6, [x28, #48]
str x7, [x28, #56]
str x8, [x28, #64]
str x9, [x28, #72]
str x10, [x28, #80]
str x11, [x28, #88]
str x12, [x28, #96]
str x13, [x28, #104]
str x14, [x28, #112]
str x15, [x28, #120]
ldr x16, [x28, #{isa}]
cbnz x16, 2f
str x19, [x28, #152]
str x20, [x28, #160]
str x21, [x28, #168]
str x22, [x28, #176]
str x23, [x28, #184]
str x24, [x28, #192]
str x25, [x28, #200]
str x26, [x28, #208]
str x29, [x28, #232]
str x30, [x28, #240]
mrs x0, nzcv
sub x17, sp, x27
str x17, [x28, #{sp}]
b 3f
2:
stp x19, x20, [x28, #{deferred}]
stp x21, x22, [x28, #{deferred}+16]
// x64 不返回 A64 PSTATE；零值与内部 interrupted sentinel 明确区分。
mov x0, #0
3:
mrs x16, fpcr
str x16, [x28, #{fpcr}]
mrs x16, fpsr
str x16, [x28, #{fpsr}]
stp q0, q1, [x28, #{q}+0]
stp q2, q3, [x28, #{q}+32]
stp q4, q5, [x28, #{q}+64]
stp q6, q7, [x28, #{q}+96]
stp q8, q9, [x28, #{q}+128]
stp q10, q11, [x28, #{q}+160]
stp q12, q13, [x28, #{q}+192]
stp q14, q15, [x28, #{q}+224]
stp q16, q17, [x28, #{q}+256]
stp q18, q19, [x28, #{q}+288]
stp q20, q21, [x28, #{q}+320]
stp q22, q23, [x28, #{q}+352]
stp q24, q25, [x28, #{q}+384]
stp q26, q27, [x28, #{q}+416]
stp q28, q29, [x28, #{q}+448]
stp q30, q31, [x28, #{q}+480]
.endm

// 不改变 NZCV 或尚未保存的 guest GPR；x16/x17 是固定 scratch。
.macro shim_publish_prep
ldr x16, [x28, #{control}]
cbz x16, .Lprep_done\@
ldr x16, [x16, #{control_message}]
cbz x16, .Lprep_done\@
mov w17, #{message_prep}
stlr w17, [x16]
.Lprep_done\@:
.endm
