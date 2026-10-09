package com.github.rosetta.workers.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

@Parcelize
data class SentryChildren(val gofer: GoferBinding?, val executors: List<ExecutorSnapshot>) :
    Parcelable
