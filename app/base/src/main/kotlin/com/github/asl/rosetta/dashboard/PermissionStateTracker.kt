package com.github.asl.rosetta.dashboard

import com.github.asl.foundation.os.RuntimePermission
import com.github.asl.foundation.os.RuntimePermissionRegistry

/**
 * Tracks live Android runtime permission states, detects newly granted capabilities across both
 * OS runtime prompts and System Settings returns, and decides whether the startup overview should
 * auto-open.
 */
internal class PermissionStateTracker {
    enum class GrantState {
        /** Every required Android permission for this capability is granted. */
        GRANTED,

        /** Missing at least one Android permission; Android's runtime prompt can be launched. */
        MISSING,

        /** Every missing permission is permanently denied and must be enabled in System Settings. */
        NEEDS_SETTINGS,
    }

    data class Item(val entry: RuntimePermissionRegistry.Entry, val state: GrantState) {
        val id: String get() = entry.id

        val isGranted: Boolean get() = state == GrantState.GRANTED
    }

    data class RefreshResult(
        val items: List<Item>,
        val grantedPermissions: Set<String>,
        val newlyGrantedCapabilities: List<RuntimePermission>,
    )

    private var observedGrantedPermissions: Set<String>? = null

    fun refresh(
        entries: List<RuntimePermissionRegistry.Entry>,
        deniedPermissions: Set<String>,
        shouldShowRationale: (String) -> Boolean,
    ): RefreshResult {
        val nowGranted = LinkedHashSet<String>()
        for (entry in entries) {
            nowGranted.addAll(entry.grantedPermissions)
        }
        val effectiveDenied = deniedPermissions - nowGranted
        val items = entries.map { entry ->
            val state = when {
                entry.isGranted -> GrantState.GRANTED

                entry.missingPermissions.all {
                    it in effectiveDenied && !shouldShowRationale(it)
                } -> GrantState.NEEDS_SETTINGS

                else -> GrantState.MISSING
            }
            Item(entry = entry, state = state)
        }
        val previous = observedGrantedPermissions
        observedGrantedPermissions = nowGranted
        val newlyGrantedCapabilities = if (previous == null) {
            emptyList()
        } else {
            val delta = nowGranted - previous
            if (delta.isEmpty()) {
                emptyList()
            } else {
                entries
                    .filter { entry -> entry.grantedPermissions.any { it in delta } }
                    .map { it.permission }
            }
        }
        return RefreshResult(
            items = items,
            grantedPermissions = nowGranted,
            newlyGrantedCapabilities = newlyGrantedCapabilities,
        )
    }

    fun shouldAutoOpen(items: List<Item>, acknowledgedIds: Set<String>): Boolean =
        items.any { !it.isGranted && it.id !in acknowledgedIds }
}
