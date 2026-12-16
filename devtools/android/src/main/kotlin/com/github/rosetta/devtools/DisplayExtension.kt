package com.github.rosetta.devtools

import com.github.rosetta.binder.annotations.BinderService

/** Extension point implemented by the host UI process to route full-screen container display. */
@BinderService
interface DisplayExtension {
    suspend fun open(containerId: String, containerName: String)

    suspend fun close()

    companion object {
        val POINT: DevToolsExtensionPoint<DisplayExtension> = DevToolsExtensionPoint(
            id = "display",
            descriptor = DisplayExtensionBinder.DESCRIPTOR,
            asClient = DisplayExtensionBinder::asClient,
            asBinder = DisplayExtensionBinder::asBinder,
        )
    }
}
