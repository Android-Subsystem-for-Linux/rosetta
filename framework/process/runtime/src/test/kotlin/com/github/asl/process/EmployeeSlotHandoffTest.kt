package com.github.asl.process

import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeType
import java.io.File
import java.nio.file.Files
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class EmployeeSlotHandoffTest {
    @Test
    fun writeReadDeleteWithExpectedIdAndPrune() {
        val dir = Files.createTempDirectory("employee-slot-handoff-test-").toFile()
        try {
            val handoff = EmployeeSlotHandoff(dir)
            val id1 = EmployeeId("emp-1")
            val id2 = EmployeeId("emp-2")
            val json = """{"spec":"line1\n\"quoted\"\u2603"}"""

            handoff.write(7, id1, EmployeeType("sentry"), json)
            val entry = handoff.read(7)
            assertNotNull(entry)
            assertEquals("emp-1", entry!!.employeeId)
            assertEquals("sentry", entry.type)
            assertEquals(json, entry.argumentsJson)

            // Deleting with a mismatched expectedId must not remove the slot's current owner.
            handoff.delete(7, expectedId = id2)
            assertNotNull(handoff.read(7))

            // Overwriting atomically replaces the slot payload.
            handoff.write(7, id2, EmployeeType("executor"), """{"nativeThreads":4}""")
            assertEquals("emp-2", handoff.read(7)?.employeeId)

            // Deleting with the matching expectedId removes the slot file.
            handoff.delete(7, expectedId = id2)
            assertNull(handoff.read(7))

            // Prune keeps only occupied canonical slot indices and sweeps orphans, leading zeros,
            // and stale .tmp files.
            handoff.write(3, id1, EmployeeType("engine"), "{}")
            handoff.write(9, id2, EmployeeType("camera"), "{}")
            val leadingZero = File(dir, "03").apply { writeText("{}") }
            val staleTmp = File(dir, ".9.123.tmp").apply { writeText("partial") }
            assertTrue(leadingZero.isFile)
            assertTrue(staleTmp.isFile)

            handoff.prune(setOf(3))
            assertNotNull(handoff.read(3))
            assertNull(handoff.read(9))
            assertFalse(leadingZero.exists())
            assertFalse(staleTmp.exists())

            // Deleting a corrupt handoff removes it after logging rather than throwing.
            val corruptFile = File(dir, "5").apply { writeText("{not-json") }
            assertNull(handoff.read(5))
            assertTrue(corruptFile.isFile)
            handoff.delete(5, expectedId = id1)
            assertFalse(corruptFile.exists())

            handoff.clearAll()
            assertNull(handoff.read(3))
        } finally {
            dir.deleteRecursively()
        }
    }

    @Test
    fun slotNameRoundTripsAndRejectsLeadingZerosOrOutOfRange() {
        assertEquals(0, EmployeeSlots.parseSlotIndex(EmployeeSlots.componentName(0)))
        assertEquals(
            EmployeeSlots.COUNT - 1,
            EmployeeSlots.parseSlotIndex(EmployeeSlots.componentName(EmployeeSlots.COUNT - 1)),
        )
        val prefix = EmployeeSlots.componentName(0).removeSuffix("0")
        assertNull(EmployeeSlots.parseSlotIndex("${prefix}01"))
        assertNull(EmployeeSlots.parseSlotIndex("$prefix${EmployeeSlots.COUNT}"))
        assertNull(EmployeeSlots.parseSlotIndex("com.github.asl.process.SupervisorService"))
    }
}
