package com.github.asl.sys.inference

import com.github.asl.binder.annotations.BinderService

/** Binder control plane between `SentryService`/`EngineService` and the shared `InferenceService`. */
@BinderService
interface InferenceControl {
    suspend fun bindContainer(containerId: String)

    suspend fun unbindContainer(containerId: String)
}
