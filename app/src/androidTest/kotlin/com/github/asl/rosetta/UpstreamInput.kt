package com.github.asl.rosetta

import android.content.Context
import java.io.File
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

@Serializable
internal data class UpstreamInput(val spec: OciSpec, val execution: Plan) {
    @Serializable
    data class Plan(
        val target: String,
        val policy: Policy,
        val discovered: List<String>,
        val shards: List<Shard>,
        @SerialName("gtest_filter") val gtestFilter: String?,
        @SerialName("discovery_sha256") val discoverySha256: String,
        @SerialName("empty_compiled_target") val emptyCompiledTarget: Boolean = false,
    )

    @Serializable
    data class Policy(
        val label: String,
        val declaration: String,
        val size: String,
        val timeout: String,
        @SerialName("timeout_explicit") val timeoutExplicit: Boolean,
        @SerialName("timeout_seconds") val timeoutSeconds: Long,
        @SerialName("shard_count") val shardCount: Int,
        @SerialName("one_sandbox") val oneSandbox: Boolean,
        @SerialName("budget_source") val budgetSource: String,
    )

    @Serializable
    data class Shard(val index: Int, val selected: List<String>, val cases: List<String>)

    companion object {
        fun read(context: Context, target: String): UpstreamInput = Json.decodeFromString(
            File(context.filesDir, "upstream-inputs/$target.json").readText(),
        )
    }
}
