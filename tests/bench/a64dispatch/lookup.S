.text
.macro start name
.p2align 6
.global \name
.type \name, %function
\name:
.endm
.macro guard
// Exactly [0,2^32), 4-byte aligned; no NZCV modification.
ror x16, x5, #2
lsr x16, x16, #30
cbnz x16, lookup_bad
.endm
.macro dense_fallback
ldr x16, [x28]
add x16, x16, x5, lsl #1
ldar x17, [x16]
cbz x17, lookup_bad
br x17
.endm
start lookup_native
br x5
start lookup_dense
guard
dense_fallback
start lookup_dense_proven
dense_fallback
start lookup_sparse
guard
ldr x16, [x28, #8]
add x16, x16, x5, lsl #3
ldar x17, [x16]
cbz x17, lookup_bad
br x17
start lookup_sparse_proven
ldr x16, [x28, #8]
ldr x17, [x16, x5, lsl #3]
cbz x17, lookup_bad
br x17
start lookup_compact
guard
ldr x16, [x28, #16]
add x16, x16, x5
ldar w17, [x16]
cbz w17, lookup_bad
ldr x16, [x28, #24]
add x17, x16, x17
br x17
start lookup_gateway
guard
ldr x16, [x28, #32]
add x17, x16, x5
br x17
start lookup_gateway_bti
guard
ldr x16, [x28, #40]
add x17, x16, x5, lsl #1
br x17
start lookup_affine
guard
ldr x16, [x28, #48]
add x17, x16, x5, lsl #3
br x17
start lookup_pic1
ldr x16, [x28, #56]
eor x16, x16, x5
cbnz x16, lookup_dense
ldr x17, [x28, #64]
br x17
start lookup_pic4
ldr x16, [x28, #56]
eor x16, x16, x5
cbz x16, 1f
ldr x16, [x28, #72]
eor x16, x16, x5
cbz x16, 2f
ldr x16, [x28, #88]
eor x16, x16, x5
cbz x16, 3f
ldr x16, [x28, #104]
eor x16, x16, x5
cbnz x16, lookup_dense
ldr x17, [x28, #112]
br x17
1: ldr x17, [x28, #64]
br x17
2: ldr x17, [x28, #80]
br x17
3: ldr x17, [x28, #96]
br x17
start lookup_hash
eor x17, x5, x5, lsr #10
eor x17, x17, x5, lsr #19
add x16, x28, #4, lsl #12
bfi x16, x17, #4, #10
ldp x16, x17, [x16]
eor x16, x16, x5
cbnz x16, 1f
br x17
1:
guard
ldr x16, [x28]
add x16, x16, x5, lsl #1
ldar x17, [x16]
cbz x17, lookup_bad
str x17, [x28, #120]
eor x17, x5, x5, lsr #10
eor x17, x17, x5, lsr #19
add x16, x28, #4, lsl #12
bfi x16, x17, #4, #10
str x5, [x16]
ldr x17, [x28, #120]
str x17, [x16, #8]
br x17
start lookup_bad
brk #1

// Common driver. Only x16/x17 are lookup scratch, x28 is the engine anchor.
// Other registers are identical harness overhead in all variants.
start lookup_loop
stp x19, x20, [sp, #-96]!
stp x21, x22, [sp, #16]
stp x23, x24, [sp, #32]
stp x25, x26, [sp, #48]
stp x27, x28, [sp, #64]
stp x29, x30, [sp, #80]
mov x28, x0
mov x19, x1
mov x21, x2
mov x23, x3
mov x10, x4
mov x22, #0
mov x0, #0
mov x27, #0xa0000000
msr nzcv, x27
adr x9, 2f
1: ldr x5, [x19, x22, lsl #3]
br x10
2: add x22, x22, #1
and x22, x22, x23
sub x21, x21, #1
cbnz x21, 1b
mrs x26, nzcv
eor x26, x26, x27
cbnz x26, lookup_bad
ldp x29, x30, [sp, #80]
ldp x27, x28, [sp, #64]
ldp x25, x26, [sp, #48]
ldp x23, x24, [sp, #32]
ldp x21, x22, [sp, #16]
ldp x19, x20, [sp], #96
ret
.section .note.GNU-stack,"",%progbits
