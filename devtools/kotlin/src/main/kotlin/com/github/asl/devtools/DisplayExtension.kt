package com.github.asl.devtools

import com.github.asl.binder.annotations.BinderService

/** Endpoint implemented by the host UI process to route full-screen container display. */
@BinderService
interface DisplayExtension {
    suspend fun open(containerId: String, containerName: String)

    suspend fun close()
}
