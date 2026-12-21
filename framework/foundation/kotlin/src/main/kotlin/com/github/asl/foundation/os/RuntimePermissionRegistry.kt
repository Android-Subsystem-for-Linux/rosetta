package com.github.asl.foundation.os

import android.content.Context
import com.github.asl.foundation.split.SplitServiceCache

/**
 * Discovers and orders all [RuntimePermission] SPI contributors bundled in the APK and installed
 * Split APKs, automatically reloading whenever the installed split fingerprint changes.
 */
class RuntimePermissionRegistry private constructor(
    private val cache: SplitServiceCache<List<RuntimePermission>>,
) {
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

    constructor(permissions: Iterable<RuntimePermission>) : this(
        SplitServiceCache.static(normalize(permissions)),
    )

    internal constructor(
        fingerprintProvider: () -> String,
        loader: () -> Iterable<RuntimePermission>,
    ) : this(
        SplitServiceCache.dynamic(
            inMemoryFingerprint = fingerprintProvider,
            loader = { normalize(loader()) },
        ),
    )

    /**
     * Evaluates live Android grant state for every applicable permission on the current device and
     * API level, preserving deterministic `(order, id)` ordering.
     */
    fun inspect(context: Context): List<Entry> = cache.get(checkLive = true).mapNotNull { perm ->
        if (!perm.isApplicable(context)) return@mapNotNull null
        val required = perm.requiredPermissions(context).distinct()
        if (required.isEmpty()) return@mapNotNull null
        val requiredSet = required.toSet()
        val missing = perm.missingPermissions(context)
            .filter { it in requiredSet }
            .distinct()
        Entry(permission = perm, requiredPermissions = required, missingPermissions = missing)
    }

    companion object {
        fun discover(context: Context): RuntimePermissionRegistry = RuntimePermissionRegistry(
            SplitServiceCache.discover(context, RuntimePermission::class.java, ::normalize),
        )

        private fun normalize(permissions: Iterable<RuntimePermission>): List<RuntimePermission> =
            buildList {
                val seen = HashSet<String>()
                for (permission in permissions) {
                    check(permission.id.isNotBlank()) { "RuntimePermission id must not be blank" }
                    check(seen.add(permission.id)) {
                        "Duplicate RuntimePermission: ${permission.id}"
                    }
                    add(permission)
                }
                sortWith(compareBy<RuntimePermission>({ it.order }, { it.id }))
            }
    }
}
