package com.github.asl.foundation

import android.content.Context

/**
 * Discovers and orders all [RuntimePermission] SPI contributors bundled in the APK and inspects
 * their live Android grant state across independent framework and runtime modules.
 */
class RuntimePermissionRegistry(permissions: Iterable<RuntimePermission>) {
    /** Live Android grant snapshot for one applicable [RuntimePermission] capability. */
    data class Entry(
        val permission: RuntimePermission,
        val requiredPermissions: List<String>,
        val missingPermissions: List<String>,
    ) {
        val id: String get() = permission.id

        val isGranted: Boolean get() = missingPermissions.isEmpty()

        val grantedPermissions: Set<String>
            get() = requiredPermissions.filterTo(LinkedHashSet()) { it !in missingPermissions }
    }

    private val ordered: List<RuntimePermission> = buildList {
        val seen = HashSet<String>()
        for (permission in permissions) {
            check(permission.id.isNotBlank()) { "RuntimePermission id must not be blank" }
            check(seen.add(permission.id)) { "Duplicate RuntimePermission: ${permission.id}" }
            add(permission)
        }
        sortWith(compareBy<RuntimePermission>({ it.order }, { it.id }))
    }

    private val byId: Map<String, RuntimePermission> = ordered.associateBy { it.id }

    fun all(): List<RuntimePermission> = ordered

    fun find(id: String): RuntimePermission? = byId[id]

    /**
     * Evaluates live Android grant state for every applicable permission on the current device and
     * API level, preserving deterministic `(order, id)` ordering.
     */
    fun inspect(context: Context): List<Entry> = ordered.mapNotNull { permission ->
        if (!permission.isApplicable(context)) return@mapNotNull null
        val required = permission.requiredPermissions(context).distinct()
        if (required.isEmpty()) return@mapNotNull null
        val requiredSet = required.toSet()
        val missing = permission.missingPermissions(context)
            .filter { it in requiredSet }
            .distinct()
        Entry(
            permission = permission,
            requiredPermissions = required,
            missingPermissions = missing,
        )
    }

    companion object {
        fun discover(context: Context): RuntimePermissionRegistry = RuntimePermissionRegistry(
            ApkServiceLoader.load(context, RuntimePermission::class.java),
        )
    }
}
