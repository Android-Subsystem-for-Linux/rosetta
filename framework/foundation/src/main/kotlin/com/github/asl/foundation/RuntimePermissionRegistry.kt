package com.github.asl.foundation

import android.content.Context

/**
 * Discovers and orders all [RuntimePermissionRequest] SPI contributors bundled in the APK so App
 * onboarding prompts can unify runtime permissions across independent framework/runtime modules.
 */
class RuntimePermissionRegistry(requests: Iterable<RuntimePermissionRequest>) {
    private val ordered: List<RuntimePermissionRequest> = buildList {
        val seen = HashSet<String>()
        for (request in requests) {
            check(request.id.isNotBlank()) { "RuntimePermissionRequest id must not be blank" }
            check(seen.add(request.id)) { "Duplicate RuntimePermissionRequest: ${request.id}" }
            add(request)
        }
        sortWith(compareBy<RuntimePermissionRequest>({ it.order }, { it.id }))
    }

    private val byId: Map<String, RuntimePermissionRequest> = ordered.associateBy { it.id }

    fun all(): List<RuntimePermissionRequest> = ordered

    fun find(id: String): RuntimePermissionRequest? = byId[id]

    fun findAll(ids: Collection<String>): List<RuntimePermissionRequest> =
        ids.mapNotNull { byId[it] }

    /**
     * Returns applicable requests that are neither already granted nor previously prompted,
     * preserving deterministic `(order, id)` ordering.
     */
    fun pending(context: Context, promptedIds: Set<String>): List<RuntimePermissionRequest> =
        ordered.filter { request ->
            request.id !in promptedIds &&
                request.isApplicable(context) &&
                request.requiredPermissions(context).isNotEmpty() &&
                !request.isGranted(context)
        }

    companion object {
        fun discover(context: Context): RuntimePermissionRegistry = RuntimePermissionRegistry(
            ApkServiceLoader.load(context, RuntimePermissionRequest::class.java),
        )
    }
}
