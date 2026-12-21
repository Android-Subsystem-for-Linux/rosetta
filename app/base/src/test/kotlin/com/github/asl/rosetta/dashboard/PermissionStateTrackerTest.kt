package com.github.asl.rosetta.dashboard

import android.content.Context
import com.github.asl.foundation.os.RuntimePermission
import com.github.asl.foundation.os.RuntimePermissionRegistry
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class PermissionStateTrackerTest {
    private class FakePermission(override val id: String, private val perms: List<String>) :
        RuntimePermission {
        override fun requiredPermissions(context: Context): List<String> = perms
    }

    private fun entry(
        id: String,
        required: List<String>,
        missing: List<String>,
    ): RuntimePermissionRegistry.Entry = RuntimePermissionRegistry.Entry(
        permission = FakePermission(id, required),
        requiredPermissions = required,
        missingPermissions = missing,
    )

    @Test
    fun classifiesGrantedMissingAndNeedsSettingsAcrossLifecycle() {
        val tracker = PermissionStateTracker()
        val cameraPerm = "android.permission.CAMERA"
        val notifPerm = "android.permission.POST_NOTIFICATIONS"

        // Cold start: notifications already granted, camera never requested.
        val initial = tracker.refresh(
            entries = listOf(
                entry("notifications", listOf(notifPerm), emptyList()),
                entry("camera", listOf(cameraPerm), listOf(cameraPerm)),
            ),
            deniedPermissions = emptySet(),
            shouldShowRationale = { false },
        )
        assertEquals(
            listOf(
                PermissionStateTracker.GrantState.GRANTED,
                PermissionStateTracker.GrantState.MISSING,
            ),
            initial.items.map { it.state },
        )
        assertEquals(emptyList<String>(), initial.newlyGrantedCapabilities.map { it.id })

        // First denial: rationale becomes true -> still promptable via OS dialog.
        val afterFirstDeny = tracker.refresh(
            entries = listOf(
                entry("notifications", listOf(notifPerm), emptyList()),
                entry("camera", listOf(cameraPerm), listOf(cameraPerm)),
            ),
            deniedPermissions = setOf(cameraPerm),
            shouldShowRationale = { it == cameraPerm },
        )
        assertEquals(PermissionStateTracker.GrantState.MISSING, afterFirstDeny.items[1].state)

        // Second denial: rationale becomes false while in denied set -> must open System Settings.
        val afterPermanentDeny = tracker.refresh(
            entries = listOf(
                entry("notifications", listOf(notifPerm), emptyList()),
                entry("camera", listOf(cameraPerm), listOf(cameraPerm)),
            ),
            deniedPermissions = setOf(cameraPerm),
            shouldShowRationale = { false },
        )
        assertEquals(
            PermissionStateTracker.GrantState.NEEDS_SETTINGS,
            afterPermanentDeny.items[1].state,
        )

        // User enables camera in System Settings and returns: transitions to GRANTED and fires diff.
        val afterSettingsGrant = tracker.refresh(
            entries = listOf(
                entry("notifications", listOf(notifPerm), emptyList()),
                entry("camera", listOf(cameraPerm), emptyList()),
            ),
            deniedPermissions = setOf(cameraPerm),
            shouldShowRationale = { false },
        )
        assertEquals(PermissionStateTracker.GrantState.GRANTED, afterSettingsGrant.items[1].state)
        assertEquals(listOf("camera"), afterSettingsGrant.newlyGrantedCapabilities.map { it.id })
        assertTrue(cameraPerm in afterSettingsGrant.grantedPermissions)

        // User revokes camera in System Settings (denied set was pruned on grant) -> back to MISSING.
        val afterRevoke = tracker.refresh(
            entries = listOf(
                entry("notifications", listOf(notifPerm), emptyList()),
                entry("camera", listOf(cameraPerm), listOf(cameraPerm)),
            ),
            deniedPermissions = emptySet(),
            shouldShowRationale = { false },
        )
        assertEquals(PermissionStateTracker.GrantState.MISSING, afterRevoke.items[1].state)
        assertEquals(emptyList<String>(), afterRevoke.newlyGrantedCapabilities.map { it.id })

        // Re-granting fires newlyGrantedCapabilities again.
        val afterRegrant = tracker.refresh(
            entries = listOf(
                entry("notifications", listOf(notifPerm), emptyList()),
                entry("camera", listOf(cameraPerm), emptyList()),
            ),
            deniedPermissions = emptySet(),
            shouldShowRationale = { false },
        )
        assertEquals(listOf("camera"), afterRegrant.newlyGrantedCapabilities.map { it.id })
    }

    @Test
    fun autoOpensOnlyWhenUnacknowledgedMissingCapabilityExists() {
        val tracker = PermissionStateTracker()
        val notif = PermissionStateTracker.Item(
            entry("notifications", listOf("android.permission.POST_NOTIFICATIONS"), emptyList()),
            PermissionStateTracker.GrantState.GRANTED,
        )
        val bt = PermissionStateTracker.Item(
            entry(
                "bluetooth",
                listOf("android.permission.BLUETOOTH_SCAN"),
                listOf("android.permission.BLUETOOTH_SCAN"),
            ),
            PermissionStateTracker.GrantState.MISSING,
        )
        val camera = PermissionStateTracker.Item(
            entry(
                "camera",
                listOf("android.permission.CAMERA"),
                listOf("android.permission.CAMERA"),
            ),
            PermissionStateTracker.GrantState.NEEDS_SETTINGS,
        )

        assertFalse(tracker.shouldAutoOpen(listOf(notif), emptySet()))
        assertTrue(tracker.shouldAutoOpen(listOf(notif, bt), setOf("notifications")))
        assertFalse(tracker.shouldAutoOpen(listOf(notif, bt), setOf("notifications", "bluetooth")))
        assertTrue(
            tracker.shouldAutoOpen(listOf(notif, bt, camera), setOf("notifications", "bluetooth")),
        )
    }
}
