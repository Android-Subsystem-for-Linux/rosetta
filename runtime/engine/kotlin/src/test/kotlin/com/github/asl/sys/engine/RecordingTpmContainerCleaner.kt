package com.github.asl.sys.engine

import android.content.Context
import com.github.asl.parcel.tpm.TpmContainerCleaner
import java.util.concurrent.CopyOnWriteArrayList

class RecordingTpmContainerCleaner : TpmContainerCleaner {
    override fun deleteContainerState(context: Context, containerId: String) {
        cleaned.add(containerId)
    }

    companion object {
        val cleaned = CopyOnWriteArrayList<String>()
    }
}
