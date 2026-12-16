package com.github.rosetta.sys.audio

import com.github.rosetta.binder.annotations.BinderService

@BinderService
interface AudioControl {
    suspend fun socketPath(): String
}
