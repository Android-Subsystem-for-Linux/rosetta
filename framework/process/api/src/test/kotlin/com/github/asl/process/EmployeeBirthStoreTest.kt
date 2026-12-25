package com.github.asl.process

import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeLaunch
import com.github.asl.parcel.process.EmployeeType
import com.github.asl.parcel.process.EmptyArgument
import org.junit.Assert.assertEquals
import org.junit.Assert.assertSame
import org.junit.Assert.assertThrows
import org.junit.Test

class EmployeeBirthStoreTest {
    private fun sampleBirth(id: String = "emp-1"): EmployeeBirth = EmployeeBirth(
        slotComponent = EmployeeSlots.componentName(0),
        launch = EmployeeLaunch(EmployeeId(id), EmployeeType("audio"), EmptyArgument),
        launchPolicy = EmployeeLaunchPolicy.OnDemand,
    )

    @Test
    fun requireBeforeClaimFails() {
        val store = EmployeeBirthStore()
        assertThrows(IllegalStateException::class.java) { store.require() }
    }

    @Test
    fun claimOncePublishesBirthAndRejectsDuplicates() {
        val store = EmployeeBirthStore()
        val first = sampleBirth("emp-1")
        val result = store.claimOnce { first }
        assertEquals(EmployeeBirthStore.ClaimResult.Claimed(first), result)
        assertSame(first, store.require())

        val duplicate = store.claimOnce { sampleBirth("emp-2") }
        assertEquals(EmployeeBirthStore.ClaimResult.Duplicate, duplicate)
        assertSame(first, store.require())
    }

    @Test
    fun rejectedClaimSealsStorePermanently() {
        val store = EmployeeBirthStore()
        assertEquals(EmployeeBirthStore.ClaimResult.Rejected, store.claimOnce { null })
        assertThrows(IllegalStateException::class.java) { store.require() }
        assertEquals(
            EmployeeBirthStore.ClaimResult.Duplicate,
            store.claimOnce { sampleBirth("late") },
        )
        assertThrows(IllegalStateException::class.java) { store.require() }
    }

    @Test
    fun throwingResolverSealsStorePermanently() {
        val store = EmployeeBirthStore()
        assertThrows(IllegalArgumentException::class.java) {
            store.claimOnce { throw IllegalArgumentException("corrupt") }
        }
        assertThrows(IllegalStateException::class.java) { store.require() }
        assertEquals(
            EmployeeBirthStore.ClaimResult.Duplicate,
            store.claimOnce { sampleBirth("after-throw") },
        )
    }
}
