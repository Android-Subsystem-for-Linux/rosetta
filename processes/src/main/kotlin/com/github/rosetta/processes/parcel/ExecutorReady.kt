package com.github.rosetta.processes.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

/* IExecutor.attach 的握手回执:guest 窗口容量 + executor 进程 pid
 * (PID/TID 仅为执行数据,不用于 isolated 管理授权)。 */
@Parcelize
data class ExecutorReady(val capacity: Long, val pid: Int, val syscallTid: Int) : Parcelable
