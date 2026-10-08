package com.github.rosetta.processes.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

@Parcelize
data class SentryChildren(val gofer: GoferBinding?, val executors: List<ExecutorSnapshot>) :
    Parcelable
