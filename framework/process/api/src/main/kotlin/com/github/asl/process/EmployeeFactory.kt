package com.github.asl.process

import android.os.Parcelable
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeLaunch
import com.github.asl.parcel.process.EmployeeType
import kotlinx.serialization.KSerializer
import kotlinx.serialization.json.Json

/**
 * SPI descriptor contributed by each Employee service domain. Supervisor uses metadata and
 * serializers without instantiating Services or loading native libraries;
 * `EmployeeServiceOverride` calls [createBirth] and [createService] inside the target
 * `:employeeN` process.
 */
abstract class EmployeeFactory<Arguments : Parcelable>(
    val type: EmployeeType,
    val argumentsType: Class<Arguments>,
    val argumentsSerializer: KSerializer<Arguments>,
    val launchPolicy: EmployeeLaunchPolicy<Arguments> = EmployeeLaunchPolicy.OnDemand,
    private val serviceFactory: () -> EmployeeService<Arguments>,
) {
    /** Decodes persisted birth arguments into an [EmployeeBirth] for Hilt injection. */
    fun createBirth(slotComponent: String, id: EmployeeId, argumentsJson: String): EmployeeBirth {
        val arguments = decodeArguments(argumentsJson)
        return EmployeeBirth(
            slotComponent = slotComponent,
            launch = EmployeeLaunch(id, type, arguments),
            launchPolicy = launchPolicy,
        )
    }

    /** Constructs the concrete zero-arg [EmployeeService] subclass. */
    fun createService(): EmployeeService<Arguments> = serviceFactory()

    fun encodeArguments(arguments: Parcelable): String = Json.encodeToString(
        argumentsSerializer,
        requireArguments(arguments),
    )

    fun decodeArguments(json: String): Arguments = Json.decodeFromString(argumentsSerializer, json)

    private fun requireArguments(arguments: Parcelable): Arguments {
        require(argumentsType.isInstance(arguments)) {
            "Expected ${argumentsType.name} for employee type ${type.value}, " +
                "got ${arguments::class.java.name}"
        }
        return requireNotNull(argumentsType.cast(arguments))
    }
}
