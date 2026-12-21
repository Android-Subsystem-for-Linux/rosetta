package com.github.asl.devtools

import com.github.asl.binder.annotations.BinderService
import com.github.asl.process.ProcessEndpoint

/** Endpoint implemented by the host UI process to route full-screen container display. */
@BinderService
interface DisplayExtension {
    suspend fun open(containerId: String, containerName: String)

    suspend fun close()

    companion object {
        val POINT: ProcessEndpoint<DisplayExtension> = ProcessEndpoint(
            id = "display",
            descriptor = DisplayExtensionBinder.DESCRIPTOR,
            asClient = DisplayExtensionBinder::asClient,
            asBinder = DisplayExtensionBinder::asBinder,
        )
    }
}
