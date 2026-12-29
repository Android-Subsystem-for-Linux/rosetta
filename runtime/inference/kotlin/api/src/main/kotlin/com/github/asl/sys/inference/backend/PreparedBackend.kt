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
 * - [virtualDirs]: optional read-only `.tar.zst` virtual directories mounted via PLT hooks before
 *   [preloadLibraryPaths] are loaded.
 * - [preloadLibraryPaths]: optional ordered absolute paths of native libraries loaded via
 *   `System.load` after [virtualDirs] are mounted and before ORT registers this backend.
 */
data class PreparedBackend(
    val id: String,
    val epName: String,
    val libraryPath: String,
    val priority: Int,
    val options: Map<String, String> = emptyMap(),
    val epContextCacheDir: String = "",
    val virtualDirs: List<VirtualTarZstDir> = emptyList(),
    val preloadLibraryPaths: List<String> = emptyList(),
)
