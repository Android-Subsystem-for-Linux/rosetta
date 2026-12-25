package com.github.asl.process

import android.content.Context
import android.content.Intent
import com.github.asl.parcel.process.EmployeeId

/** Virtual manifest Service slot naming and bind-Intent helpers backed by [EmployeeSlotManifest]. */
object EmployeeSlots {
    private const val EXTRA_EMPLOYEE_ID = "asl.employee.id"

    const val COUNT: Int = EmployeeSlotManifest.COUNT

    fun componentName(index: Int): String {
        require(index in 0 until COUNT) { "Employee slot index out of range: $index" }
        return "${EmployeeSlotManifest.CLASS_PREFIX}$index"
    }

    fun allComponents(): List<String> = List(COUNT, ::componentName)

    fun parseSlotIndex(className: String): Int? {
        if (!className.startsWith(EmployeeSlotManifest.CLASS_PREFIX)) return null
        val suffix = className.substring(EmployeeSlotManifest.CLASS_PREFIX.length)
        if (suffix.isEmpty() || (suffix.length > 1 && suffix[0] == '0')) return null
        if (!suffix.all { it in '0'..'9' }) return null
        val index = suffix.toIntOrNull() ?: return null
        return index.takeIf { it in 0 until COUNT }
    }

    fun bindIntent(context: Context, component: String, id: EmployeeId): Intent = Intent()
        .setClassName(context, component)
        .setIdentifier(id.value)
        .putExtra(EXTRA_EMPLOYEE_ID, id.value)

    internal fun employeeIdFrom(intent: Intent): EmployeeId? =
        intent.getStringExtra(EXTRA_EMPLOYEE_ID)?.takeIf { it.isNotEmpty() }?.let(::EmployeeId)
}
