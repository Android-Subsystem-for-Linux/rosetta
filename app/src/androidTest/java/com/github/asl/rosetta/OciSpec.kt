package com.github.asl.rosetta

import kotlinx.serialization.Serializable

@Serializable
internal data class OciSpec(
    val ociVersion: String,
    val root: Root,
    val process: Process,
    val mounts: List<Mount> = emptyList(),
    val linux: Linux? = null,
    val hostname: String? = null,
    val annotations: Map<String, String> = emptyMap(),
) {
    @Serializable
    data class Root(val path: String, val readonly: Boolean = false)

    @Serializable
    data class Process(
        val cwd: String,
        val args: List<String>,
        val env: List<String> = emptyList(),
        val terminal: Boolean = false,
        val user: User? = null,
        val capabilities: Capabilities? = null,
    )

    @Serializable
    data class User(val uid: Int, val gid: Int)

    @Serializable
    data class Capabilities(
        val bounding: List<String> = emptyList(),
        val effective: List<String> = emptyList(),
        val permitted: List<String> = emptyList(),
        val inheritable: List<String> = emptyList(),
        val ambient: List<String> = emptyList(),
    )

    @Serializable
    data class Mount(val destination: String, val type: String, val source: String? = null)

    @Serializable
    data class Linux(val namespaces: List<Namespace>)

    @Serializable
    data class Namespace(val type: String)
}
