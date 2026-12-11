package com.github.rosetta.worker

import com.github.rosetta.worker.SupervisorDatabase.WorkerRow
import com.github.rosetta.worker.parcel.ProcessState
import com.github.rosetta.worker.parcel.WorkerDescription
import com.github.rosetta.worker.parcel.WorkerId
import com.github.rosetta.worker.parcel.WorkerLaunch

class WorkerStore internal constructor(
    private val database: SupervisorDatabase,
    private val factories: RoleFactoryRegistry,
) {
    data class Record(
        val launch: WorkerLaunch,
        val component: String?,
        val parent: WorkerId?,
        val name: String?,
        val state: ProcessState,
        val instanceToken: String?,
        val pid: Int?,
        val uid: Int?,
        val exitCode: Int?,
    ) {
        val id get() = launch.id
    }

    class NameTaken(name: String) : IllegalStateException("Worker name already exists: $name")

    class ComponentsExhausted : IllegalStateException("Worker components exhausted")

    private val dao = database.workers()

    /** A child needs a live parent; any Worker name must be globally free, including dead holders. */
    suspend fun reserve(
        launch: WorkerLaunch,
        components: List<String>,
        parent: WorkerId?,
        name: String?,
    ): String {
        val snapshot = factories.get(launch.role).encodeArguments(launch.arguments)
        return database.transaction {
            if (parent != null) {
                val owner = dao.get(parent)
                check(
                    owner != null && owner.state != ProcessState.STOPPING &&
                        owner.state != ProcessState.DEAD,
                ) { "Parent Worker ${parent.value} is gone" }
            }
            if (name != null && dao.named(name) != null) {
                throw NameTaken(name)
            }
            val occupied = dao.occupiedComponents().toSet()
            val component = components.firstOrNull { it !in occupied }
                ?: throw ComponentsExhausted()
            dao.insert(WorkerRow(launch.id, launch.role, snapshot, component, parent, name))
            component
        }
    }

    suspend fun get(id: WorkerId): Record? = dao.get(id)?.let(::record)

    suspend fun all(): List<Record> = dao.all().map(::record)

    suspend fun readyIds(): List<WorkerId> = dao.readyIds()

    suspend fun children(parent: WorkerId): List<Record> = dao.children(parent).map(::record)

    suspend fun named(name: String): Record? = dao.named(name)?.let(::record)

    suspend fun occupiedCount(): Int = dao.occupiedCount()

    suspend fun describe(value: WorkerDescription) {
        check(
            dao.describe(
                value.launch.id,
                value.instanceToken,
                value.pid,
                value.uid,
            ) == 1,
        ) { "Worker birth changed" }
    }

    suspend fun ready(id: WorkerId, component: String) {
        check(dao.ready(id, component) == 1) { "Worker reservation changed" }
    }

    suspend fun stopping(id: WorkerId) {
        dao.stopping(id)
    }

    suspend fun dead(id: WorkerId, component: String): Boolean = dao.dead(id, component) == 1

    suspend fun reportExit(id: WorkerId, code: Int) {
        dao.reportExit(id, code)
    }

    /** A dead Worker that reported no exit code was killed with code. */
    suspend fun killed(id: WorkerId, code: Int) {
        dao.killed(id, code)
    }

    /** Callers have seen the Worker DEAD; a stop racing its death may have retired it first. */
    suspend fun retire(id: WorkerId) {
        dao.deleteDead(id)
    }

    private fun record(row: WorkerRow) = Record(
        WorkerLaunch(
            row.id,
            row.role,
            factories.get(row.role).decodeArguments(row.argumentsJson),
        ),
        row.component,
        row.parent,
        row.name,
        row.state,
        row.instanceToken,
        row.pid,
        row.uid,
        row.exitCode,
    )
}
