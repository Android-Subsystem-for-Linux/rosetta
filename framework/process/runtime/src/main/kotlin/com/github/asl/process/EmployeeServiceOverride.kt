package com.github.asl.process

import android.app.Service
import android.content.Intent
import android.util.Log
import com.github.asl.foundation.os.ProcessContext
import com.github.asl.foundation.split.ServiceOverride
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeType
import com.google.auto.service.AutoService
import dagger.hilt.EntryPoint
import dagger.hilt.EntryPoints
import dagger.hilt.InstallIn
import dagger.hilt.components.SingletonComponent

/**
 * Intercepts virtual manifest slot components (`EmployeeSlot0..N`) inside
 * `SplitComponentFactory.instantiateService`, claims the process's sole [EmployeeBirth] into
 * Hilt's [EmployeeBirthStore], and constructs the zero-arg [EmployeeService] subclass directly.
 */
@AutoService(ServiceOverride::class)
class EmployeeServiceOverride : ServiceOverride {
    @EntryPoint
    @InstallIn(SingletonComponent::class)
    interface Dependencies {
        fun birthStore(): EmployeeBirthStore

        fun slotHandoff(): EmployeeSlotHandoff

        fun factories(): EmployeeFactoryRegistry
    }

    override fun instantiate(className: String, intent: Intent?): Service? {
        val slotIndex = EmployeeSlots.parseSlotIndex(className) ?: return null
        val deps = EntryPoints.get(ProcessContext.application, Dependencies::class.java)
        var selectedFactory: EmployeeFactory<*>? = null
        val claim = deps.birthStore().claimOnce {
            val entry = deps.slotHandoff().read(slotIndex)
            if (entry == null) {
                Log.w(TAG, "Missing or unreadable birth handoff for slot $slotIndex ($className)")
                return@claimOnce null
            }
            val type = try {
                EmployeeType(entry.type)
            } catch (error: IllegalArgumentException) {
                Log.w(
                    TAG,
                    "Invalid employee type in slot $slotIndex handoff: ${entry.type}",
                    error,
                )
                return@claimOnce null
            }
            val factory = deps.factories().find(type)
            if (factory == null) {
                Log.w(TAG, "No EmployeeFactory installed for ${type.value} on slot $slotIndex")
                return@claimOnce null
            }
            try {
                factory.createBirth(
                    slotComponent = className,
                    id = EmployeeId(entry.employeeId),
                    argumentsJson = entry.argumentsJson,
                ).also { selectedFactory = factory }
            } catch (error: Throwable) {
                Log.e(
                    TAG,
                    "Failed to decode birth for ${type.value} on slot $slotIndex",
                    error,
                )
                null
            }
        }
        return when (claim) {
            is EmployeeBirthStore.ClaimResult.Claimed -> {
                val factory = checkNotNull(selectedFactory)
                try {
                    factory.createService()
                } catch (error: Throwable) {
                    Log.e(
                        TAG,
                        "Failed to instantiate ${factory.type.value} on slot $slotIndex",
                        error,
                    )
                    RejectedEmployeeService()
                }
            }

            EmployeeBirthStore.ClaimResult.Duplicate -> {
                Log.w(TAG, "Rejecting duplicate Employee birth in process for slot $slotIndex")
                RejectedEmployeeService()
            }

            EmployeeBirthStore.ClaimResult.Rejected -> RejectedEmployeeService()
        }
    }

    private companion object {
        const val TAG = "EmployeeServiceOverride"
    }
}
