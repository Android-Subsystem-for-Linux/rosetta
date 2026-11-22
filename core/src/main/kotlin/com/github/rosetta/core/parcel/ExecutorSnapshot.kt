package com.github.rosetta.core.parcel

import android.os.Parcelable
import kotlinx.parcelize.Parcelize

@Parcelize
data class ExecutorSnapshot(val binding: ExecutorBinding, val usage: ExecutorUsage) : Parcelable
