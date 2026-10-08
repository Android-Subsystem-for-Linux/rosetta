package com.github.rosetta.processes.parcel

import android.os.Parcelable
import com.github.rosetta.a64shim.Bootstrap
import kotlinx.parcelize.Parcelize

@Parcelize
data class ExecutorBootstrap(
    val minimumCapacity: Long,
    val stubStart: Long,
    val stubEnd: Long,
    val contextQueue: Long,
    val contextRegion: Long,
    val spinningQueue: Long,
    val sysmsgStack: Long,
    val perThreadMemory: Long,
    val sharedStackOffset: Long,
    val messageOffset: Long,
    val syscallFileOffset: Long,
    val syscallStubAddress: Long,
    val memoryFileId: Int,
    val deepSleepTicks: Long,
    val maximumThreads: Int,
    val hwcap1: Long,
    val hwcap2: Long,
    val threadPriority: Int,
) : Parcelable {
    fun native() = Bootstrap(
        minimumCapacity = minimumCapacity.toULong(),
        stubStart = stubStart.toULong(),
        stubEnd = stubEnd.toULong(),
        contextQueue = contextQueue.toULong(),
        contextRegion = contextRegion.toULong(),
        spinningQueue = spinningQueue.toULong(),
        sysmsgStack = sysmsgStack.toULong(),
        perThreadMemory = perThreadMemory.toULong(),
        sharedStackOffset = sharedStackOffset.toULong(),
        messageOffset = messageOffset.toULong(),
        syscallFileOffset = syscallFileOffset.toULong(),
        syscallStubAddress = syscallStubAddress.toULong(),
        memoryFileId = memoryFileId,
        deepSleepTicks = deepSleepTicks.toULong(),
        maximumThreads = maximumThreads.toUInt(),
        hwcap1 = hwcap1.toULong(),
        hwcap2 = hwcap2.toULong(),
        threadPriority = threadPriority,
    )
}
