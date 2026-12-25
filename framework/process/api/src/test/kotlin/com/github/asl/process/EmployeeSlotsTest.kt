package com.github.asl.process

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class EmployeeSlotsTest {
    @Test
    fun parseSlotIndexAcceptsCanonicalRangeOnly() {
        assertEquals(0, EmployeeSlots.parseSlotIndex("${EmployeeSlotManifest.CLASS_PREFIX}0"))
        assertEquals(
            EmployeeSlots.COUNT - 1,
            EmployeeSlots.parseSlotIndex(
                "${EmployeeSlotManifest.CLASS_PREFIX}${EmployeeSlots.COUNT - 1}",
            ),
        )
        assertNull(
            EmployeeSlots.parseSlotIndex(
                "${EmployeeSlotManifest.CLASS_PREFIX}${EmployeeSlots.COUNT}",
            ),
        )
        assertNull(EmployeeSlots.parseSlotIndex("${EmployeeSlotManifest.CLASS_PREFIX}00"))
        assertNull(EmployeeSlots.parseSlotIndex("${EmployeeSlotManifest.CLASS_PREFIX}01"))
        assertNull(EmployeeSlots.parseSlotIndex("${EmployeeSlotManifest.CLASS_PREFIX}+1"))
        assertNull(EmployeeSlots.parseSlotIndex("${EmployeeSlotManifest.CLASS_PREFIX}-0"))
        assertNull(EmployeeSlots.parseSlotIndex("${EmployeeSlotManifest.CLASS_PREFIX}-1"))
        assertNull(EmployeeSlots.parseSlotIndex("${EmployeeSlotManifest.CLASS_PREFIX}abc"))
        assertNull(EmployeeSlots.parseSlotIndex("com.example.Other0"))
    }
}
