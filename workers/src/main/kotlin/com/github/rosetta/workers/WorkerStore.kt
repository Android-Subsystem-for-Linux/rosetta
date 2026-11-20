package com.github.rosetta.workers

import com.github.rosetta.workers.SupervisorDatabase.WorkerRow
import com.github.rosetta.workers.parcel.ProcessState
import com.github.rosetta.workers.parcel.WorkerDescription
import com.github.rosetta.workers.parcel.WorkerId
import com.github.rosetta.workers.parcel.WorkerLaunch

class WorkerStore internal constructor(
    private val database: SupervisorDatabase,
    private val factories: RoleFactoryRegistry,
) {
    data class Record(
        val launch: WorkerLaunch,
        val component: String?,
        val state: ProcessState,
        val instanceToken: String?,
        val pid: Int?,
        val uid: Int?,
    ) {
        val id get() = launch.id
    }

    class ComponentsExhausted : IllegalStateException("Worker components exhausted")

    private val dao = database.workers()

    suspend fun reserve(launch: WorkerLaunch, components: List<String>): String {
        val snapshot = factories.get(launch.role).encodeArguments(launch.arguments)
        return database.transaction {
            val occupied = dao.all().mapNotNull { it.component }.toSet()
            val component = components.firstOrNull { it !in occupied }
                ?: throw ComponentsExhausted()
            dao.insert(WorkerRow(launch.id, launch.role, snapshot, component))
            component
        }
    }

    suspend fun get(id: WorkerId): Record? = dao.get(id)?.let(::record)
    suspend fun all(): List<Record> = dao.all().map(::record)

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
    suspend fun retire(id: WorkerId) = database.retireWorker(id)

    private fun record(row: WorkerRow) = Record(
        WorkerLaunch(
            row.id,
            row.role,
            factories.get(row.role).decodeArguments(row.argumentsJson),
        ),
        row.component,
        row.state,
        row.instanceToken,
        row.pid,
        row.uid,
    )
}
