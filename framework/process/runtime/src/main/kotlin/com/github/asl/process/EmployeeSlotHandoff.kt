package com.github.asl.process

import android.content.Context
import android.os.Process
import android.util.Log
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeType
import java.io.File
import java.io.IOException
import java.nio.file.AtomicMoveNotSupportedException
import java.nio.file.Files
import java.nio.file.StandardCopyOption
import java.util.UUID
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

/**
 * Lock-free per-slot birth handoff store backed by atomic files under
 * `noBackupFilesDir/employee-slots/<slotIndex>`. `:supervisor` writes before `bindService` while
 * holding the `UNIQUE(component)` reservation in `supervisor.db`, `:employeeN` reads once inside
 * `SplitComponentFactory.instantiateService`, and `:supervisor` deletes with `expectedId`
 * verification before releasing the slot in `supervisor.db`.
 */
class EmployeeSlotHandoff internal constructor(private val directory: File) {
    @Serializable
    internal data class Entry(val employeeId: String, val type: String, val argumentsJson: String)

    internal fun write(slotIndex: Int, id: EmployeeId, type: EmployeeType, argumentsJson: String) {
        check(directory.mkdirs() || directory.isDirectory) {
            "Failed to create employee slot handoff directory ${directory.absolutePath}"
        }
        val payload = Json.encodeToString(
            Entry.serializer(),
            Entry(id.value, type.value, argumentsJson),
        )
        val tmp = File(directory, ".$slotIndex.${Process.myPid()}.${UUID.randomUUID()}.tmp")
        val target = File(directory, slotIndex.toString())
        try {
            tmp.writeText(payload)
            moveAtomically(tmp, target)
        } catch (error: Throwable) {
            tmp.delete()
            throw error
        }
    }

    internal fun read(slotIndex: Int): Entry? {
        val file = File(directory, slotIndex.toString())
        if (!file.isFile) return null
        return try {
            Json.decodeFromString(Entry.serializer(), file.readText())
        } catch (error: Exception) {
            Log.w(TAG, "Failed to read employee slot handoff $slotIndex", error)
            null
        }
    }

    internal fun delete(slotIndex: Int, expectedId: EmployeeId) {
        val file = File(directory, slotIndex.toString())
        if (!file.isFile) return
        val existing = read(slotIndex)
        if (existing != null && existing.employeeId != expectedId.value) return
        file.delete()
    }

    internal fun prune(occupiedSlotIndices: Set<Int>) {
        val files = directory.listFiles() ?: return
        for (file in files) {
            if (!file.isFile) continue
            val name = file.name
            val slotIndex = name.toIntOrNull()
            if (name.endsWith(".tmp") || slotIndex == null || slotIndex !in occupiedSlotIndices) {
                file.delete()
            }
        }
    }

    internal fun clearAll() {
        val files = directory.listFiles() ?: return
        for (file in files) {
            if (file.isFile) file.delete()
        }
    }

    private fun moveAtomically(source: File, target: File) {
        try {
            Files.move(
                source.toPath(),
                target.toPath(),
                StandardCopyOption.REPLACE_EXISTING,
                StandardCopyOption.ATOMIC_MOVE,
            )
        } catch (_: AtomicMoveNotSupportedException) {
            Files.move(
                source.toPath(),
                target.toPath(),
                StandardCopyOption.REPLACE_EXISTING,
            )
        } catch (error: IOException) {
            throw error
        }
    }

    companion object {
        private const val TAG = "EmployeeSlotHandoff"
        private const val DIR_NAME = "employee-slots"

        fun forContext(context: Context): EmployeeSlotHandoff =
            EmployeeSlotHandoff(File(context.noBackupFilesDir, DIR_NAME))

        /**
         * Test-only isolated directory factory to avoid touching `:supervisor`'s live slot
         * directory.
         */
        fun inDirectory(directory: File): EmployeeSlotHandoff = EmployeeSlotHandoff(directory)
    }
}
