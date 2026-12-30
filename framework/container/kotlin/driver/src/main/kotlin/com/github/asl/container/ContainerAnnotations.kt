package com.github.asl.container

/** Canonical `dev.asl.*` OCI container annotation keys shared across Kotlin container drivers. */
object ContainerAnnotations {
    const val PREFIX = "dev.asl."

    const val AUDIO = "${PREFIX}audio"
    const val BLUETOOTH = "${PREFIX}bluetooth"
    const val CA_CERTS = "${PREFIX}ca-certs"
    const val CAMERA = "${PREFIX}camera"
    const val CODEC = "${PREFIX}codec"
    const val GRAPHICS = "${PREFIX}graphics"
    const val GRAPHICS_VULKAN_DRIVER = "${PREFIX}graphics.vulkan-driver"
    const val INFERENCE = "${PREFIX}inference"
    const val TPM = "${PREFIX}tpm"
    const val TPM_NAME = "${PREFIX}tpm.name"
    const val USB = "${PREFIX}usb"
}
