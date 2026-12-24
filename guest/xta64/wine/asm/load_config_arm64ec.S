// ARM64EC PE LoadConfig (328 B / 0x148), CHPE v2 metadata (116 B, 29 fields),
// .00cfg hybrid dispatch pointers, __icall_helper_arm64ec, and #__chkstk_arm64ec.

.text
.balign 16
.globl __icall_helper_arm64ec
__icall_helper_arm64ec:
    stp fp, lr, [sp, #-16]!
    mov fp, sp
    adrp x16, __os_arm64x_check_icall
    ldr x16, [x16, #:lo12:__os_arm64x_check_icall]
    blr x16
    ldp fp, lr, [sp], #16
    br x11

// ARM64EC stack probe: x15 = allocation size >> 4 (in 16-byte units).
// 严格逐页探测至目标页底（target_page = (sp - size) & -4096），绝不多探测 1 页。
.balign 16
.globl "#__chkstk_arm64ec"
"#__chkstk_arm64ec":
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

.balign 16
.globl "#__CxxFrameHandler3"
"#__CxxFrameHandler3":
    mov w0, #1
    ret

.section .00cfg, "dr"
.balign 8
.globl __os_arm64x_dispatch_call_no_redirect
__os_arm64x_dispatch_call_no_redirect:
    .8byte 0
.globl __os_arm64x_dispatch_ret
__os_arm64x_dispatch_ret:
    .8byte 0
.globl __os_arm64x_check_icall
.globl __os_arm64x_dispatch_icall
__os_arm64x_check_icall:
__os_arm64x_dispatch_icall:
    .8byte 0
.globl __os_arm64x_check_call
.globl __os_arm64x_dispatch_call
__os_arm64x_check_call:
__os_arm64x_dispatch_call:
    .8byte 0
.globl __os_arm64x_check_icall_cfg
.globl __os_arm64x_dispatch_icall_cfg
__os_arm64x_check_icall_cfg:
__os_arm64x_dispatch_icall_cfg:
    .8byte 0
.globl __os_arm64x_get_x64_information
__os_arm64x_get_x64_information:
    .8byte 0
.globl __os_arm64x_set_x64_information
__os_arm64x_set_x64_information:
    .8byte 0
.globl __os_arm64x_dispatch_fptr
.globl __os_arm64x_x64_jump
__os_arm64x_dispatch_fptr:
__os_arm64x_x64_jump:
    .8byte 0
.globl __os_arm64x_helper3
__os_arm64x_helper3:
    .8byte 0
.globl __os_arm64x_helper4
__os_arm64x_helper4:
    .8byte 0
.globl __os_arm64x_helper5
__os_arm64x_helper5:
    .8byte 0
.globl __os_arm64x_helper6
__os_arm64x_helper6:
    .8byte 0
.globl __os_arm64x_helper7
__os_arm64x_helper7:
    .8byte 0
.globl __os_arm64x_helper8
__os_arm64x_helper8:
    .8byte 0

.section .rdata, "dr"
.balign 8
.globl _load_config_used
_load_config_used:
    .4byte 0x148                        // Size = 328 bytes (IMAGE_LOAD_CONFIG_DIRECTORY64)
    .zero 0xc4                          // Fields up to offset 0xc8
    .8byte __chpe_metadata              // +0xc8: CHPEMetadataPointer
    .zero 0x78                          // Remainder up to 0x148

// IMAGE_ARM64EC_METADATA (Version 2, 29 x u32 = 116 bytes, matching Wine & LLD 21)
.balign 8
.globl __chpe_metadata
__chpe_metadata:
    .4byte 2                                            // +0x00 Version
    .4byte __hybrid_code_map@imgrel                     // +0x04 CodeMap
    .4byte __hybrid_code_map_count                      // +0x08 CodeMapCount
    .4byte __x64_code_ranges_to_entry_points@imgrel     // +0x0c CodeRangesToEntryPoints
    .4byte __arm64x_redirection_metadata@imgrel         // +0x10 RedirectionMetadata
    .4byte __os_arm64x_dispatch_call_no_redirect@imgrel // +0x14
    .4byte __os_arm64x_dispatch_ret@imgrel              // +0x18
    .4byte __os_arm64x_dispatch_call@imgrel             // +0x1c
    .4byte __os_arm64x_dispatch_icall@imgrel            // +0x20
    .4byte __os_arm64x_dispatch_icall_cfg@imgrel        // +0x24
    .4byte __arm64x_native_entrypoint@imgrel            // +0x28 AlternateEntryPoint
    .4byte __hybrid_auxiliary_iat@imgrel                // +0x2c AuxiliaryIAT
    .4byte __x64_code_ranges_to_entry_points_count      // +0x30
    .4byte __arm64x_redirection_metadata_count          // +0x34
    .4byte __os_arm64x_get_x64_information@imgrel       // +0x38
    .4byte __os_arm64x_set_x64_information@imgrel       // +0x3c
    .4byte __arm64x_extra_rfe_table@imgrel              // +0x40
    .4byte __arm64x_extra_rfe_table_size                // +0x44
    .4byte __os_arm64x_dispatch_fptr@imgrel             // +0x48
    .4byte __hybrid_auxiliary_iat_copy@imgrel           // +0x4c
    .4byte __hybrid_auxiliary_delayload_iat@imgrel      // +0x50
    .4byte __hybrid_auxiliary_delayload_iat_copy@imgrel // +0x54
    .4byte __hybrid_image_info_bitfield                 // +0x58
    .4byte __os_arm64x_helper3@imgrel                   // +0x5c
    .4byte __os_arm64x_helper4@imgrel                   // +0x60
    .4byte __os_arm64x_helper5@imgrel                   // +0x64
    .4byte __os_arm64x_helper6@imgrel                   // +0x68
    .4byte __os_arm64x_helper7@imgrel                   // +0x6c
    .4byte __os_arm64x_helper8@imgrel                   // +0x70
