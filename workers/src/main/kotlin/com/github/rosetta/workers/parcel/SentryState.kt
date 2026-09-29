package com.github.rosetta.workers.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

/* 内核侧真相:supervisor 恢复对账与 reconcile 用。 */
@Parcelize
data class SentryState(
    val state: Int,
    val exitCode: Int,
) : Parcelable
