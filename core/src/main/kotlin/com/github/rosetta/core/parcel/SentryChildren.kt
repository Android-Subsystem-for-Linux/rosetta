package com.github.rosetta.core.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

@Parcelize
data class SentryChildren(val executors: List<ExecutorSnapshot>) : Parcelable
