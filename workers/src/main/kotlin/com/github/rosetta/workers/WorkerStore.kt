package com.github.rosetta.workers

import com.github.rosetta.workers.parcel.ProcessState
import com.github.rosetta.workers.parcel.WorkerDescription
import com.github.rosetta.workers.parcel.WorkerId
import com.github.rosetta.workers.parcel.WorkerLaunch

interface WorkerStore {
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

    suspend fun reserve(launch: WorkerLaunch, components: List<String>): String
    suspend fun get(id: WorkerId): Record?
    suspend fun all(): List<Record>
    suspend fun describe(value: WorkerDescription)
    suspend fun ready(id: WorkerId, component: String)
    suspend fun stopping(id: WorkerId)
    suspend fun dead(id: WorkerId, component: String): Boolean
    suspend fun retire(id: WorkerId)
}
