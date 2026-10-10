package com.github.rosetta.workers.parcel

import android.os.Parcelable
import com.github.rosetta.proto.hosted.ExecutorReady as ReadyMetadata
import kotlinx.parcelize.Parcelize

/* IExecutor.attach 的握手回执:guest 窗口容量 + executor 进程 pid
 * (PID/TID 仅为执行数据,不用于管理授权)。 */
@Parcelize
data class ExecutorReady(val metadata: ReadyMetadata) : Parcelable
