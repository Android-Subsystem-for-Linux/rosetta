package com.github.asl.sys.inference.backend

/** Descriptor returned by [InferenceBackendProvider.prepare] for registration with ONNX Runtime. */
data class PreparedBackend(
    val id: String,
    val epName: String,
    val libraryPath: String,
    val priority: Int,
    val options: Map<String, String> = emptyMap(),
)
