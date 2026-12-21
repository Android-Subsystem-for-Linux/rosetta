package com.github.asl.foundation

import android.content.Context

/**
 * Discovers and orders all [RuntimePermission] SPI contributors bundled in the APK and installed
 * Split APKs, automatically reloading whenever the installed split fingerprint changes.
 */
class RuntimePermissionRegistry private constructor(
    private val fingerprintProvider: (() -> String)?,
    private val loader: (() -> Iterable<RuntimePermission>)?,
    initialFingerprint: String,
    initialPermissions: Iterable<RuntimePermission>,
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

    private data class Snapshot(val fingerprint: String, val ordered: List<RuntimePermission>)

    private val lock = Any()

    @Volatile
    private var snapshot = Snapshot(initialFingerprint, normalize(initialPermissions))

    constructor(permissions: Iterable<RuntimePermission>) : this(
        fingerprintProvider = null,
        loader = null,
        initialFingerprint = "",
        initialPermissions = permissions,
    )

    internal constructor(
        fingerprintProvider: () -> String,
        loader: () -> Iterable<RuntimePermission>,
    ) : this(
        fingerprintProvider = fingerprintProvider,
        loader = loader,
        initialFingerprint = fingerprintProvider(),
        initialPermissions = loader(),
    )

    /**
     * Evaluates live Android grant state for every applicable permission on the current device and
     * API level, preserving deterministic `(order, id)` ordering.
     */
    fun inspect(context: Context): List<Entry> = currentOrdered().mapNotNull { permission ->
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

    private fun currentOrdered(): List<RuntimePermission> {
        val fpProvider = fingerprintProvider ?: return snapshot.ordered
        val reload = loader ?: return snapshot.ordered
        val live = fpProvider()
        val current = snapshot
        if (current.fingerprint == live) return current.ordered
        return synchronized(lock) {
            val latest = snapshot
            if (latest.fingerprint == live) {
                latest.ordered
            } else {
                val updated = Snapshot(live, normalize(reload()))
                snapshot = updated
                updated.ordered
            }
        }
    }

    companion object {
        fun discover(context: Context): RuntimePermissionRegistry {
            val appContext = context.applicationContext ?: context
            val fingerprint = { ApkServiceLoader.splitFingerprint(appContext) }
            val loader = { ApkServiceLoader.load(appContext, RuntimePermission::class.java) }
            return RuntimePermissionRegistry(fingerprint, loader)
        }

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
