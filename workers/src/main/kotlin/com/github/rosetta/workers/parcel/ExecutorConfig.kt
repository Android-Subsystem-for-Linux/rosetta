package com.github.rosetta.workers.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize
import com.github.rosetta.a64shim.Bootstrap

@Parcelize
data class ExecutorConfig(
    val minimumCapacity:Long,val stubStart:Long,val stubEnd:Long,
    val contextQueue:Long,val contextRegion:Long,val spinningQueue:Long,
    val sysmsgStack:Long,val perThreadMemory:Long,val sharedStackOffset:Long,
    val messageOffset:Long,val syscallFileOffset:Long,val syscallStubAddress:Long,
    val memoryFileId:Int,val deepSleepTicks:Long,val maximumThreads:Int,
    val hwcap1:Long,val hwcap2:Long,val threadPriority:Int,
) : Parcelable {
    fun native()=Bootstrap(minimumCapacity.toULong(),stubStart.toULong(),stubEnd.toULong(),
        contextQueue.toULong(),contextRegion.toULong(),spinningQueue.toULong(),sysmsgStack.toULong(),perThreadMemory.toULong(),
        sharedStackOffset.toULong(),messageOffset.toULong(),syscallFileOffset.toULong(),syscallStubAddress.toULong(),
        memoryFileId,deepSleepTicks.toULong(),maximumThreads.toUInt(),hwcap1.toULong(),hwcap2.toULong(),threadPriority)
}
