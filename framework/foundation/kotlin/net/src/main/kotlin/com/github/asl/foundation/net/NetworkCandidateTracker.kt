package com.github.asl.foundation.net

import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/** Pure candidate network snapshot fed into [NetworkCandidateTracker]. */
internal data class ObservedNetwork(
    val handle: Long,
    val validated: Boolean = false,
    val interfaceNames: Set<String> = emptySet(),
)

/**
 * Pure platform-independent candidate network filter and priority selector shared by
 * [AndroidNetworkTracker] and unit tests.
 *
 * Prefers the first validated matching candidate, falls back to the first matching unvalidated
 * candidate, and fails closed to [BoundNetworkState.Unavailable] when no candidate matches.
 */
internal class NetworkCandidateTracker(private val spec: NetworkBindSpec) {
    private val stateFlow = MutableStateFlow<BoundNetworkState>(BoundNetworkState.Unavailable)
    val state: StateFlow<BoundNetworkState> = stateFlow.asStateFlow()

    private val candidates = LinkedHashMap<Long, ObservedNetwork>()

    @Synchronized
    fun onUpdate(network: ObservedNetwork, replaceExisting: Boolean = false) {
        if (replaceExisting) {
            candidates.clear()
        }
        if (matches(network)) {
            candidates[network.handle] = network
        } else {
            candidates.remove(network.handle)
        }
        recompute()
    }

    @Synchronized
    fun onLost(handle: Long) {
        if (candidates.remove(handle) != null) {
            recompute()
        }
    }

    private fun matches(network: ObservedNetwork): Boolean = when (spec) {
        is NetworkBindSpec.Transport -> network.handle != 0L

        is NetworkBindSpec.Interface ->
            network.handle != 0L && spec.name in network.interfaceNames
    }

    private fun recompute() {
        val chosen = candidates.values.firstOrNull { it.validated }
            ?: candidates.values.firstOrNull()
        val next = if (chosen != null) {
            BoundNetworkState.Available(chosen.handle)
        } else {
            BoundNetworkState.Unavailable
        }
        if (stateFlow.value != next) {
            stateFlow.value = next
        }
    }
}
