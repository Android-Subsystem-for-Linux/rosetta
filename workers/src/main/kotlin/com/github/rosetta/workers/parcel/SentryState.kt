package com.github.rosetta.workers.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

/* 内核侧真相:supervisor 恢复对账与 reconcile 用。
 * workerId/containerId 是回报方的自我声明——认养时与台账交叉校验,
 * 识破占用槽位的陈旧进程(它们带着旧身份应答);pid 落台账供强杀。 */
@Parcelize
data class SentryState(
    val state: Int,
    val exitCode: Int,
    val workerId: String = "",
    val containerId: String = "",
    val pid: Int = 0,
    val memoryBackend: Int = -1,
) : Parcelable
