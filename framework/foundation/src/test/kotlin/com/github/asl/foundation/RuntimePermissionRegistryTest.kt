package com.github.asl.foundation

import android.content.Context
import org.junit.Assert.assertEquals
import org.junit.Test

class RuntimePermissionRegistryTest {
    private class StubRequest(
        override val id: String,
        override val order: Int = RuntimePermissionRequest.DEFAULT_ORDER,
        private val applicable: Boolean = true,
        private val perms: List<String> = listOf("android.permission.FAKE"),
        private val granted: Boolean = false,
    ) : RuntimePermissionRequest {
        override fun isApplicable(context: Context): Boolean = applicable

        override fun requiredPermissions(context: Context): List<String> = perms

        override fun isGranted(context: Context): Boolean = granted
    }

    @Test
    fun ordersRequestsByOrderThenIdAndFiltersPending() {
        val registry = RuntimePermissionRegistry(
            listOf(
                StubRequest(id = "camera", order = 300),
                StubRequest(id = "bluetooth", order = 200),
                StubRequest(id = "notifications", order = 100),
                StubRequest(id = "audio", order = 200),
                StubRequest(id = "unavailable", order = 50, applicable = false),
                StubRequest(id = "already_granted", order = 60, granted = true),
                StubRequest(id = "empty_perms", order = 70, perms = emptyList()),
            ),
        )

        assertEquals(
            listOf(
                "unavailable",
                "already_granted",
                "empty_perms",
                "notifications",
                "audio",
                "bluetooth",
                "camera",
            ),
            registry.all().map { it.id },
        )

        val dummyContext = android.content.ContextWrapper(null)
        assertEquals(
            listOf("notifications", "audio", "camera"),
            registry.pending(dummyContext, promptedIds = setOf("bluetooth")).map { it.id },
        )
        assertEquals(
            listOf("notifications", "bluetooth"),
            registry.findAll(listOf("notifications", "missing", "bluetooth")).map { it.id },
        )
    }

    @Test(expected = IllegalStateException::class)
    fun rejectsDuplicateIds() {
        RuntimePermissionRegistry(
            listOf(
                StubRequest(id = "bluetooth", order = 100),
                StubRequest(id = "bluetooth", order = 200),
            ),
        )
    }
}
