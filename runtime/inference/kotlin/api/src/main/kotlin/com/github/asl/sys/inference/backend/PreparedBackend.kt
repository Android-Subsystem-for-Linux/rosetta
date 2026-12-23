package com.github.asl.sys.inference.backend

/**
 * Descriptor returned by [InferenceBackendProvider.prepare] for registration with ONNX Runtime.
 *
 * - [epName]: canonical ORT Execution Provider name (e.g. `"QNNExecutionProvider"`,
 *   `"NeuroPilotExecutionProvider"`).
 * - [options]: unprefixed provider options (the Rust engine prefixes them with `"<epName>."` when
 *   attaching devices via `SessionBuilder::with_devices`).
 * - [epContextCacheDir]: optional SoC-scoped directory for generic content-addressed EPContext
 *   compiled-graph caching (empty disables caching).
 */
data class PreparedBackend(
    val id: String,
    val epName: String,
    val libraryPath: String,
    val priority: Int,
    val options: Map<String, String> = emptyMap(),
    val epContextCacheDir: String = "",
)
