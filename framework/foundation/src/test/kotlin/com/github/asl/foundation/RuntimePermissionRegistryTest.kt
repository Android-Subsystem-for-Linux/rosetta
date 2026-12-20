package com.github.asl.foundation

import android.content.Context
import android.content.ContextWrapper
import android.content.pm.PackageManager
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class RuntimePermissionRegistryTest {
    private class StubPermission(
        override val id: String,
        override val order: Int = RuntimePermission.DEFAULT_ORDER,
        private val applicable: Boolean = true,
        private val perms: List<String> = listOf("android.permission.FAKE"),
        private val missing: List<String>? = null,
    ) : RuntimePermission {
        override fun isApplicable(context: Context): Boolean = applicable

        override fun requiredPermissions(context: Context): List<String> = perms

        override fun missingPermissions(context: Context): List<String> =
            missing ?: super.missingPermissions(context)
    }

    private class FakePermissionContext(private val granted: Set<String>) : ContextWrapper(null) {
        override fun checkSelfPermission(permission: String): Int = if (permission in granted) {
            PackageManager.PERMISSION_GRANTED
        } else {
            PackageManager.PERMISSION_DENIED
        }
    }

    @Test
    fun ordersByOrderThenIdAndInspectsLiveGrantState() {
        val registry = RuntimePermissionRegistry(
            listOf(
                StubPermission(
                    id = "camera",
                    order = 300,
                    perms = listOf("android.permission.CAMERA"),
                ),
                StubPermission(
                    id = "bluetooth",
                    order = 200,
                    perms = listOf(
                        "android.permission.BLUETOOTH_SCAN",
                        "android.permission.BLUETOOTH_CONNECT",
                        "android.permission.BLUETOOTH_SCAN",
                    ),
                ),
                StubPermission(
                    id = "notifications",
                    order = 100,
                    perms = listOf("android.permission.POST_NOTIFICATIONS"),
                ),
                StubPermission(
                    id = "audio",
                    order = 200,
                    perms = listOf("android.permission.RECORD_AUDIO"),
                ),
                StubPermission(id = "unavailable", order = 50, applicable = false),
                StubPermission(id = "empty_perms", order = 70, perms = emptyList()),
            ),
        )

        assertEquals(
            listOf(
                "unavailable",
                "empty_perms",
                "notifications",
                "audio",
                "bluetooth",
                "camera",
            ),
            registry.all().map { it.id },
        )

        val context = FakePermissionContext(
            granted = setOf(
                "android.permission.POST_NOTIFICATIONS",
                "android.permission.BLUETOOTH_SCAN",
            ),
        )
        val inspected = registry.inspect(context)
        assertEquals(
            listOf("notifications", "audio", "bluetooth", "camera"),
            inspected.map { it.id },
        )

        val notifications = inspected[0]
        assertTrue(notifications.isGranted)
        assertEquals(emptyList<String>(), notifications.missingPermissions)
        assertEquals(
            setOf("android.permission.POST_NOTIFICATIONS"),
            notifications.grantedPermissions,
        )

        val bluetooth = inspected[2]
        assertFalse(bluetooth.isGranted)
        assertEquals(
            listOf("android.permission.BLUETOOTH_SCAN", "android.permission.BLUETOOTH_CONNECT"),
            bluetooth.requiredPermissions,
        )
        assertEquals(
            listOf("android.permission.BLUETOOTH_CONNECT"),
            bluetooth.missingPermissions,
        )
        assertEquals(
            setOf("android.permission.BLUETOOTH_SCAN"),
            bluetooth.grantedPermissions,
        )
    }

    @Test(expected = IllegalStateException::class)
    fun rejectsDuplicateIds() {
        RuntimePermissionRegistry(
            listOf(
                StubPermission(id = "bluetooth", order = 100),
                StubPermission(id = "bluetooth", order = 200),
            ),
        )
    }

    @Test(expected = IllegalStateException::class)
    fun rejectsBlankIds() {
        RuntimePermissionRegistry(listOf(StubPermission(id = "   ")))
    }
}
