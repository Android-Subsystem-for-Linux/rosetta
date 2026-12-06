package com.github.rosetta.app

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable

@Serializable
internal data class UpstreamRunReport(
    val label: String,
    val rc: Int,
    val started: List<String> = emptyList(),
    val completed: List<String> = emptyList(),
    val failed: List<String> = emptyList(),
    val cases: List<String> = emptyList(),
    val error: String? = null,
    @SerialName("exit_completed") val exitCompleted: List<String> = emptyList(),
    @SerialName("container_id") val containerId: String? = null,
    @SerialName("timings_seconds") val timingsSeconds: Map<String, Double> = emptyMap(),
    @SerialName("process_rc") val processRc: Int? = null,
    @SerialName("fixture_error") val fixtureError: String? = null,
)
