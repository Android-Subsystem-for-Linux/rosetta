package com.github.rosetta.workers.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

/* ISandbox.attach 的握手回执:guest 窗口容量 + worker 进程 pid
 * (pid 落 supervisor 台账,slot 复用/killWorker 前按它强杀)。 */
@Parcelize
data class AttachResult(
    val capacity: Long,
    val pid: Int,
    val syscallTid:Int,
) : Parcelable
