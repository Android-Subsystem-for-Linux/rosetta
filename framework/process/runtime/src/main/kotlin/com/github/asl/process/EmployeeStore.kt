package com.github.asl.process

import com.github.asl.parcel.process.EmployeeDescription
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeLaunch
import com.github.asl.parcel.process.ProcessState
import com.github.asl.process.SupervisorDatabase.EmployeeRow
import java.util.concurrent.atomic.AtomicInteger

class EmployeeStore internal constructor(
    private val database: SupervisorDatabase,
    private val factories: EmployeeFactoryRegistry,
) {
    data class Record(
        val launch: EmployeeLaunch,
        val argumentsJson: String,
        val component: String?,
        val parent: EmployeeId?,
        val name: String?,
        val state: ProcessState,
        val instanceToken: String?,
        val pid: Int?,
        val uid: Int?,
        val exitCode: Int?,
    ) {
        val id get() = launch.id
    }

    class NameTaken(name: String) : IllegalStateException("Employee name already exists: $name")

    class ComponentsExhausted : IllegalStateException("Employee components exhausted")

    private val dao = database.employees()
    private val nextComponentCursor = AtomicInteger(0)

    /** A child needs a live parent; any Employee name must be globally free, including dead holders. */
    suspend fun reserve(
        launch: EmployeeLaunch,
        components: List<String>,
        parent: EmployeeId?,
        name: String?,
    ): String {
        val snapshot = factories.get(launch.type).encodeArguments(launch.arguments)
        return database.transaction {
            if (parent != null) {
                val owner = dao.get(parent)
                check(
                    owner != null && owner.state != ProcessState.STOPPING &&
                        owner.state != ProcessState.DEAD,
                ) { "Parent Employee ${parent.value} is gone" }
            }
            if (name != null && dao.named(name) != null) {
                throw NameTaken(name)
            }
            val occupied = dao.occupiedComponents().toSet()
            val count = components.size
            val start = if (count > 0) Math.floorMod(nextComponentCursor.get(), count) else 0
            var chosenIdx = -1
            for (offset in 0 until count) {
                val idx = (start + offset) % count
                if (components[idx] !in occupied) {
                    chosenIdx = idx
                    break
                }
            }
            if (chosenIdx < 0) throw ComponentsExhausted()
            val component = components[chosenIdx]
            dao.insert(EmployeeRow(launch.id, launch.type, snapshot, component, parent, name))
            nextComponentCursor.set((chosenIdx + 1) % count)
            component
        }
    }

    suspend fun get(id: EmployeeId): Record? = dao.get(id)?.let(::record)

    suspend fun all(): List<Record> = dao.all().map(::record)

    suspend fun readyIds(): List<EmployeeId> = dao.readyIds()

    suspend fun children(parent: EmployeeId): List<Record> = dao.children(parent).map(::record)

    suspend fun named(name: String): Record? = dao.named(name)?.let(::record)

    suspend fun describe(value: EmployeeDescription) {
        check(
            dao.describe(
                value.launch.id,
                value.instanceToken,
                value.pid,
                value.uid,
            ) == 1,
        ) { "Employee birth changed" }
    }

    suspend fun ready(id: EmployeeId, component: String) {
        check(dao.ready(id, component) == 1) { "Employee reservation changed" }
    }

    suspend fun stopping(id: EmployeeId) {
        dao.stopping(id)
    }

    suspend fun dead(id: EmployeeId, component: String): Boolean = dao.dead(id, component) == 1

    suspend fun reportExit(id: EmployeeId, code: Int) {
        dao.reportExit(id, code)
    }

    /** A dead Employee that reported no exit code was killed with code. */
    suspend fun killed(id: EmployeeId, code: Int) {
        dao.killed(id, code)
    }

    /** Callers have seen the Employee DEAD; a stop racing its death may have retired it first. */
    suspend fun retire(id: EmployeeId) {
        dao.deleteDead(id)
    }

    /**
     * Removes persisted rows whose `EmployeeType` is no longer registered (for example after an
     * optional Split APK was uninstalled) before recovery decodes their arguments.
     */
    suspend fun purgeUnknownTypes(): List<EmployeeRow> = database.transaction {
        val unknown = dao.all().filter { factories.find(it.type) == null }
        for (row in unknown) {
            dao.delete(row.id)
        }
        unknown
    }

    private fun record(row: EmployeeRow) = Record(
        launch = EmployeeLaunch(
            row.id,
            row.type,
            factories.get(row.type).decodeArguments(row.argumentsJson),
        ),
        argumentsJson = row.argumentsJson,
        component = row.component,
        parent = row.parent,
        name = row.name,
        state = row.state,
        instanceToken = row.instanceToken,
        pid = row.pid,
        uid = row.uid,
        exitCode = row.exitCode,
    )
}
