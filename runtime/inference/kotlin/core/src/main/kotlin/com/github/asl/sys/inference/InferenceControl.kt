package com.github.asl.sys.inference

import com.github.asl.binder.annotations.BinderService

/** Binder control plane between `SentryRole`/`EngineRole` and the shared `InferenceRole`. */
@BinderService
interface InferenceControl {
    suspend fun caps(): String

    suspend fun bindContainer(containerId: String)

    suspend fun unbindContainer(containerId: String)
}
